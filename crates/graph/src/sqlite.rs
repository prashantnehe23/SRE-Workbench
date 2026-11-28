//! SQLite + petgraph implementation of [`GraphStore`]. Facts live in two SQLite tables;
//! petgraph answers path queries over the edges.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use petgraph::algo::astar;
use petgraph::graph::DiGraph;
use rusqlite::{Connection, OptionalExtension, Row, params};
use sre_core::{Id, Status};

use crate::record::{
    Batch, Direction, EdgeKey, EdgeKind, EdgeRecord, FactKey, GraphError, Neighbour, NodeKind,
    NodeRecord, StoredFact,
};
use crate::store::GraphStore;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS nodes (
    id TEXT PRIMARY KEY, kind TEXT NOT NULL, status TEXT NOT NULL, body TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS edges (
    kind TEXT NOT NULL, from_id TEXT NOT NULL, to_id TEXT NOT NULL,
    status TEXT NOT NULL, body TEXT NOT NULL,
    PRIMARY KEY (kind, from_id, to_id));
CREATE INDEX IF NOT EXISTS edges_from ON edges (from_id);
CREATE INDEX IF NOT EXISTS edges_to ON edges (to_id);
CREATE INDEX IF NOT EXISTS nodes_status ON nodes (status);
CREATE INDEX IF NOT EXISTS edges_status ON edges (status);
";

pub struct SqliteGraph {
    conn: Mutex<Connection>,
}

fn sql(context: &str) -> impl Fn(rusqlite::Error) -> GraphError + '_ {
    move |e| GraphError::backend(context, e)
}

fn status_str(status: Status) -> &'static str {
    match status {
        Status::Proposed => "proposed",
        Status::Verified => "verified",
        Status::Approved => "approved",
        Status::Rejected => "rejected",
    }
}

fn parse_status(s: &str) -> Result<Status, GraphError> {
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .find(|st| status_str(*st) == s)
    .ok_or_else(|| GraphError::Invalid {
        context: "stored status".into(),
        message: format!("unknown status `{s}`"),
    })
}

fn invalid(context: &str, message: impl ToString) -> GraphError {
    GraphError::Invalid {
        context: context.into(),
        message: message.to_string(),
    }
}

fn id_of(s: String) -> Result<Id, GraphError> {
    Id::new(s).map_err(|e| invalid("stored id", e))
}

/// Columns: kind, id, status, body (starting at `o`).
fn node_from(row: &Row<'_>, o: usize) -> Result<NodeRecord, GraphError> {
    let get = |i: usize| row.get::<_, String>(o + i).map_err(sql("read node row"));
    let (kind, id, status, body) = (get(0)?, get(1)?, get(2)?, get(3)?);
    Ok(NodeRecord {
        kind: NodeKind::parse(&kind).ok_or_else(|| invalid("stored node kind", &kind))?,
        id: id_of(id)?,
        status: parse_status(&status)?,
        body: serde_json::from_str(&body).map_err(|e| invalid("stored node body", e))?,
    })
}

/// Columns: kind, from_id, to_id, status, body (starting at `o`).
fn edge_from(row: &Row<'_>, o: usize) -> Result<EdgeRecord, GraphError> {
    let get = |i: usize| row.get::<_, String>(o + i).map_err(sql("read edge row"));
    let (kind, from, to, status, body) = (get(0)?, get(1)?, get(2)?, get(3)?, get(4)?);
    Ok(EdgeRecord {
        kind: EdgeKind::parse(&kind).ok_or_else(|| invalid("stored edge kind", &kind))?,
        from: id_of(from)?,
        to: id_of(to)?,
        status: parse_status(&status)?,
        body: serde_json::from_str(&body).map_err(|e| invalid("stored edge body", e))?,
    })
}

impl SqliteGraph {
    /// Open (creating if needed) the graph file at `path`.
    pub fn open(path: &Path) -> Result<Self, GraphError> {
        let conn = Connection::open(path)
            .map_err(|e| GraphError::backend(format!("open {}", path.display()), e))?;
        conn.execute_batch(SCHEMA).map_err(sql("create schema"))?;
        Ok(Self {
            conn: Mutex::new(conn),
        })
    }

    fn conn(&self) -> Result<MutexGuard<'_, Connection>, GraphError> {
        self.conn
            .lock()
            .map_err(|_| GraphError::backend("lock connection", "mutex poisoned"))
    }
}

impl GraphStore for SqliteGraph {
    fn upsert_batch(&self, batch: &Batch) -> Result<(), GraphError> {
        let mut conn = self.conn()?;
        let tx = conn.transaction().map_err(sql("begin batch"))?;
        {
            let mut put_node = tx
                .prepare_cached(
                    "INSERT INTO nodes (id, kind, status, body) VALUES (?1, ?2, ?3, ?4)
                     ON CONFLICT(id) DO UPDATE SET kind=?2, status=?3, body=?4",
                )
                .map_err(sql("prepare node upsert"))?;
            for node in &batch.nodes {
                put_node
                    .execute(params![
                        node.id.as_str(),
                        node.kind.as_str(),
                        status_str(node.status),
                        node.body.to_string()
                    ])
                    .map_err(sql("upsert node"))?;
            }
            let mut exists = tx
                .prepare_cached("SELECT 1 FROM nodes WHERE id = ?1")
                .map_err(sql("prepare endpoint check"))?;
            let mut put_edge = tx
                .prepare_cached(
                    "INSERT INTO edges (kind, from_id, to_id, status, body) VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT(kind, from_id, to_id) DO UPDATE SET status=?4, body=?5",
                )
                .map_err(sql("prepare edge upsert"))?;
            for edge in &batch.edges {
                for end in [&edge.from, &edge.to] {
                    let found = exists
                        .exists(params![end.as_str()])
                        .map_err(sql("check endpoint"))?;
                    if !found {
                        return Err(GraphError::MissingEndpoint {
                            edge: edge.key(),
                            missing: end.clone(),
                        });
                    }
                }
                put_edge
                    .execute(params![
                        edge.kind.as_str(),
                        edge.from.as_str(),
                        edge.to.as_str(),
                        status_str(edge.status),
                        edge.body.to_string()
                    ])
                    .map_err(sql("upsert edge"))?;
            }
        }
        tx.commit().map_err(sql("commit batch"))
    }

    fn get_node(&self, id: &Id) -> Result<Option<NodeRecord>, GraphError> {
        let conn = self.conn()?;
        let found = conn
            .query_row(
                "SELECT kind, id, status, body FROM nodes WHERE id = ?1",
                params![id.as_str()],
                |row| Ok(node_from(row, 0)),
            )
            .optional()
            .map_err(sql("get node"))?;
        found.transpose()
    }

    fn get_edge(&self, key: &EdgeKey) -> Result<Option<EdgeRecord>, GraphError> {
        let conn = self.conn()?;
        let found = conn
            .query_row(
                "SELECT kind, from_id, to_id, status, body FROM edges
                 WHERE kind = ?1 AND from_id = ?2 AND to_id = ?3",
                params![key.kind.as_str(), key.from.as_str(), key.to.as_str()],
                |row| Ok(edge_from(row, 0)),
            )
            .optional()
            .map_err(sql("get edge"))?;
        found.transpose()
    }

    fn neighbours(
        &self,
        id: &Id,
        direction: Direction,
        kind: Option<EdgeKind>,
    ) -> Result<Vec<Neighbour>, GraphError> {
        let (near, far) = match direction {
            Direction::Outgoing => ("from_id", "to_id"),
            Direction::Incoming => ("to_id", "from_id"),
        };
        let query = format!(
            "SELECT e.kind, e.from_id, e.to_id, e.status, e.body, n.kind, n.id, n.status, n.body
             FROM edges e JOIN nodes n ON n.id = e.{far}
             WHERE e.{near} = ?1 AND (?2 IS NULL OR e.kind = ?2)
             ORDER BY e.kind, n.id"
        );
        let conn = self.conn()?;
        let mut stmt = conn
            .prepare_cached(&query)
            .map_err(sql("prepare neighbours"))?;
        let rows = stmt
            .query_map(params![id.as_str(), kind.map(EdgeKind::as_str)], |row| {
                Ok(edge_from(row, 0).and_then(|edge| {
                    Ok(Neighbour {
                        edge,
                        node: node_from(row, 5)?,
                    })
                }))
            })
            .map_err(sql("neighbours"))?;
        rows.map(|r| r.map_err(sql("neighbours row"))?).collect()
    }

    fn path(&self, from: &Id, to: &Id, max_hops: usize) -> Result<Option<Vec<Id>>, GraphError> {
        if self.get_node(from)?.is_none() || self.get_node(to)?.is_none() {
            return Ok(None);
        }
        if from == to {
            return Ok(Some(vec![from.clone()]));
        }
        let pairs: Vec<(String, String)> = {
            let conn = self.conn()?;
            let mut stmt = conn
                .prepare_cached("SELECT DISTINCT from_id, to_id FROM edges")
                .map_err(sql("prepare path edges"))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .map_err(sql("path edges"))?;
            rows.collect::<Result<_, _>>()
                .map_err(sql("path edge row"))?
        };
        let mut graph: DiGraph<&str, ()> = DiGraph::new();
        let mut index = HashMap::new();
        for (a, b) in &pairs {
            let ia = *index
                .entry(a.as_str())
                .or_insert_with(|| graph.add_node(a.as_str()));
            let ib = *index
                .entry(b.as_str())
                .or_insert_with(|| graph.add_node(b.as_str()));
            graph.add_edge(ia, ib, ());
        }
        let (Some(&start), Some(&goal)) = (index.get(from.as_str()), index.get(to.as_str())) else {
            return Ok(None);
        };
        let found = astar(&graph, start, |n| n == goal, |_| 1usize, |_| 0usize);
        match found {
            Some((hops, nodes)) if hops <= max_hops => nodes
                .into_iter()
                .map(|n| id_of(graph[n].to_owned()))
                .collect::<Result<Vec<_>, _>>()
                .map(Some),
            _ => Ok(None),
        }
    }

    fn set_status(&self, key: &FactKey, status: Status) -> Result<(), GraphError> {
        let mut conn = self.conn()?;
        let tx = conn.transaction().map_err(sql("begin set_status"))?;
        let (select, update, args): (&str, &str, Vec<String>) = match key {
            FactKey::Node(id) => (
                "SELECT body FROM nodes WHERE id = ?1",
                "UPDATE nodes SET status = ?2, body = ?3 WHERE id = ?1",
                vec![id.as_str().to_owned()],
            ),
            FactKey::Edge(k) => (
                "SELECT body FROM edges WHERE kind = ?1 AND from_id = ?4 AND to_id = ?5",
                "UPDATE edges SET status = ?2, body = ?3 WHERE kind = ?1 AND from_id = ?4 AND to_id = ?5",
                vec![
                    k.kind.as_str().to_owned(),
                    k.from.as_str().to_owned(),
                    k.to.as_str().to_owned(),
                ],
            ),
        };
        let body: Option<String> = match key {
            FactKey::Node(_) => tx.query_row(select, params![args[0]], |r| r.get(0)),
            FactKey::Edge(_) => tx.query_row(
                "SELECT body FROM edges WHERE kind = ?1 AND from_id = ?2 AND to_id = ?3",
                params![args[0], args[1], args[2]],
                |r| r.get(0),
            ),
        }
        .optional()
        .map_err(sql("read body for set_status"))?;
        let Some(body) = body else {
            return Err(GraphError::NotFound {
                what: key.to_string(),
            });
        };
        let mut value: serde_json::Value =
            serde_json::from_str(&body).map_err(|e| invalid("stored body", e))?;
        value["envelope"]["status"] = status_str(status).into();
        match key {
            FactKey::Node(_) => tx.execute(update, params![args[0], status_str(status), value.to_string()]),
            FactKey::Edge(_) => tx.execute(
                "UPDATE edges SET status = ?4, body = ?5 WHERE kind = ?1 AND from_id = ?2 AND to_id = ?3",
                params![args[0], args[1], args[2], status_str(status), value.to_string()],
            ),
        }
        .map_err(sql("update status"))?;
        tx.commit().map_err(sql("commit set_status"))
    }

    fn list_by_status(&self, status: Status) -> Result<Vec<StoredFact>, GraphError> {
        let conn = self.conn()?;
        let mut out = Vec::new();
        let mut nodes = conn
            .prepare_cached(
                "SELECT kind, id, status, body FROM nodes WHERE status = ?1 ORDER BY id",
            )
            .map_err(sql("prepare list nodes"))?;
        for row in nodes
            .query_map(params![status_str(status)], |r| Ok(node_from(r, 0)))
            .map_err(sql("list nodes"))?
        {
            out.push(StoredFact::Node(row.map_err(sql("list nodes row"))??));
        }
        let mut edges = conn
            .prepare_cached(
                "SELECT kind, from_id, to_id, status, body FROM edges WHERE status = ?1
                 ORDER BY kind, from_id, to_id",
            )
            .map_err(sql("prepare list edges"))?;
        for row in edges
            .query_map(params![status_str(status)], |r| Ok(edge_from(r, 0)))
            .map_err(sql("list edges"))?
        {
            out.push(StoredFact::Edge(row.map_err(sql("list edges row"))??));
        }
        Ok(out)
    }
}
