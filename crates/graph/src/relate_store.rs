//! Relate implementation of [`GraphStore`] (S0.3 spike). Nodes are `(:Fact {id, kind, status,
//! body})`; edges are relationships typed by their kind, carrying `status` and `body`.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Mutex, MutexGuard};

use relate::{Connection, Database, QueryResult, Value};
use sre_core::{Id, Status};

use crate::record::{
    Batch, Direction, EdgeKey, EdgeKind, EdgeRecord, FactKey, GraphError, Neighbour, NodeKind,
    NodeRecord, StoredFact,
};
use crate::store::GraphStore;

/// Relate refuses explicit path bounds above this by default.
const MAX_TRAVERSAL_DEPTH: usize = 500;

pub struct RelateGraph {
    // Field order matters: the connection must drop before the database.
    conn: Mutex<Connection>,
    _db: Database,
}

fn be(context: &str) -> impl Fn(relate::Error) -> GraphError + '_ {
    move |e| GraphError::backend(context, e)
}

fn s(v: &str) -> Value {
    Value::String(v.into())
}

fn map(entries: Vec<(&str, Value)>) -> Value {
    Value::Map(std::sync::Arc::new(
        entries
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect::<BTreeMap<_, _>>(),
    ))
}

fn list(items: Vec<Value>) -> Value {
    Value::List(std::sync::Arc::new(items))
}

fn params(entries: Vec<(&str, Value)>) -> BTreeMap<String, Value> {
    entries
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v))
        .collect()
}

fn status_str(status: Status) -> &'static str {
    match status {
        Status::Proposed => "proposed",
        Status::Verified => "verified",
        Status::Approved => "approved",
        Status::Rejected => "rejected",
    }
}

fn parse_status(v: &str) -> Result<Status, GraphError> {
    [
        Status::Proposed,
        Status::Verified,
        Status::Approved,
        Status::Rejected,
    ]
    .into_iter()
    .find(|st| status_str(*st) == v)
    .ok_or_else(|| invalid("stored status", format!("unknown status `{v}`")))
}

fn invalid(context: &str, message: impl ToString) -> GraphError {
    GraphError::Invalid {
        context: context.into(),
        message: message.to_string(),
    }
}

fn text<'a>(row: &'a [Value], i: usize, what: &str) -> Result<&'a str, GraphError> {
    row.get(i).and_then(Value::as_string).ok_or_else(|| {
        invalid(
            "query result",
            format!("column {i} ({what}) is not a string"),
        )
    })
}

fn node_from(row: &[Value], o: usize) -> Result<NodeRecord, GraphError> {
    let (id, kind, status, body) = (
        text(row, o, "id")?,
        text(row, o + 1, "kind")?,
        text(row, o + 2, "status")?,
        text(row, o + 3, "body")?,
    );
    Ok(NodeRecord {
        kind: NodeKind::parse(kind).ok_or_else(|| invalid("stored node kind", kind))?,
        id: Id::new(id).map_err(|e| invalid("stored id", e))?,
        status: parse_status(status)?,
        body: serde_json::from_str(body).map_err(|e| invalid("stored node body", e))?,
    })
}

fn edge_from(row: &[Value], o: usize) -> Result<EdgeRecord, GraphError> {
    let (kind, from, to, status, body) = (
        text(row, o, "kind")?,
        text(row, o + 1, "from")?,
        text(row, o + 2, "to")?,
        text(row, o + 3, "status")?,
        text(row, o + 4, "body")?,
    );
    Ok(EdgeRecord {
        kind: EdgeKind::parse(kind).ok_or_else(|| invalid("stored edge kind", kind))?,
        from: Id::new(from).map_err(|e| invalid("stored id", e))?,
        to: Id::new(to).map_err(|e| invalid("stored id", e))?,
        status: parse_status(status)?,
        body: serde_json::from_str(body).map_err(|e| invalid("stored edge body", e))?,
    })
}

impl RelateGraph {
    /// Open (creating if needed) the store at `path`. A `.rl` path is a single-file store.
    pub fn open(path: &Path) -> Result<Self, GraphError> {
        let uri = path
            .to_str()
            .ok_or_else(|| invalid("store path", "path is not valid UTF-8"))?;
        let db = Database::open(uri).map_err(be("open store"))?;
        let mut conn = db.connect().map_err(be("connect"))?;
        conn.query("CREATE INDEX fact_id IF NOT EXISTS FOR (n:Fact) ON (n.id)")
            .map_err(be("create index"))?;
        Ok(Self {
            conn: Mutex::new(conn),
            _db: db,
        })
    }

    fn conn(&self) -> Result<MutexGuard<'_, Connection>, GraphError> {
        self.conn
            .lock()
            .map_err(|_| GraphError::backend("lock connection", "mutex poisoned"))
    }
}

fn run(
    conn: &mut Connection,
    cypher: &str,
    p: Vec<(&str, Value)>,
    ctx: &str,
) -> Result<QueryResult, GraphError> {
    conn.query_with_params(cypher, params(p)).map_err(be(ctx))
}

fn write_batch(conn: &mut Connection, batch: &Batch) -> Result<(), GraphError> {
    if !batch.nodes.is_empty() {
        let rows = batch
            .nodes
            .iter()
            .map(|n| {
                map(vec![
                    ("id", s(n.id.as_str())),
                    ("kind", s(n.kind.as_str())),
                    ("status", s(status_str(n.status))),
                    ("body", s(&n.body.to_string())),
                ])
            })
            .collect();
        run(
            conn,
            "UNWIND $rows AS r MERGE (n:Fact {id: r.id}) SET n.kind = r.kind, n.status = r.status, n.body = r.body",
            vec![("rows", list(rows))],
            "upsert nodes",
        )?;
    }
    if batch.edges.is_empty() {
        return Ok(());
    }
    // Endpoints must exist (nodes of this batch are already written inside the transaction).
    let mut wanted: Vec<&str> = batch
        .edges
        .iter()
        .flat_map(|e| [e.from.as_str(), e.to.as_str()])
        .collect();
    wanted.sort_unstable();
    wanted.dedup();
    let found = run(
        conn,
        "UNWIND $ids AS i MATCH (n:Fact {id: i}) RETURN n.id",
        vec![("ids", list(wanted.iter().map(|w| s(w)).collect()))],
        "check endpoints",
    )?;
    if found.rows.len() != wanted.len() {
        let present: Vec<&str> = found
            .rows
            .iter()
            .filter_map(|r| r.first().and_then(Value::as_string))
            .collect();
        for edge in &batch.edges {
            for end in [&edge.from, &edge.to] {
                if !present.contains(&end.as_str()) {
                    return Err(GraphError::MissingEndpoint {
                        edge: edge.key(),
                        missing: end.clone(),
                    });
                }
            }
        }
    }
    for kind in EdgeKind::ALL {
        let rows: Vec<Value> = batch
            .edges
            .iter()
            .filter(|e| e.kind == kind)
            .map(|e| {
                map(vec![
                    ("from", s(e.from.as_str())),
                    ("to", s(e.to.as_str())),
                    ("status", s(status_str(e.status))),
                    ("body", s(&e.body.to_string())),
                ])
            })
            .collect();
        if rows.is_empty() {
            continue;
        }
        // The relationship type comes from a closed enum, never from user input.
        let cypher = format!(
            "UNWIND $rows AS r MATCH (a:Fact {{id: r.from}}), (b:Fact {{id: r.to}}) \
             MERGE (a)-[e:{}]->(b) SET e.status = r.status, e.body = r.body",
            kind.as_str()
        );
        run(conn, &cypher, vec![("rows", list(rows))], "upsert edges")?;
    }
    Ok(())
}

impl GraphStore for RelateGraph {
    fn upsert_batch(&self, batch: &Batch) -> Result<(), GraphError> {
        let mut conn = self.conn()?;
        conn.begin().map_err(be("begin batch"))?;
        match write_batch(&mut conn, batch) {
            Ok(()) => conn.commit().map(|_| ()).map_err(be("commit batch")),
            Err(err) => {
                conn.rollback().map_err(be("rollback batch"))?;
                Err(err)
            }
        }
    }

    fn get_node(&self, id: &Id) -> Result<Option<NodeRecord>, GraphError> {
        let mut conn = self.conn()?;
        let r = run(
            &mut conn,
            "MATCH (n:Fact {id: $id}) RETURN n.id, n.kind, n.status, n.body",
            vec![("id", s(id.as_str()))],
            "get node",
        )?;
        r.rows.first().map(|row| node_from(row, 0)).transpose()
    }

    fn get_edge(&self, key: &EdgeKey) -> Result<Option<EdgeRecord>, GraphError> {
        let mut conn = self.conn()?;
        let cypher = format!(
            "MATCH (a:Fact {{id: $from}})-[e:{}]->(b:Fact {{id: $to}}) \
             RETURN type(e), a.id, b.id, e.status, e.body",
            key.kind.as_str()
        );
        let r = run(
            &mut conn,
            &cypher,
            vec![("from", s(key.from.as_str())), ("to", s(key.to.as_str()))],
            "get edge",
        )?;
        r.rows.first().map(|row| edge_from(row, 0)).transpose()
    }

    fn neighbours(
        &self,
        id: &Id,
        direction: Direction,
        kind: Option<EdgeKind>,
    ) -> Result<Vec<Neighbour>, GraphError> {
        let rel = kind.map_or(String::new(), |k| format!(":{}", k.as_str()));
        let pattern = match direction {
            Direction::Outgoing => format!("(a:Fact {{id: $id}})-[e{rel}]->(b:Fact)"),
            Direction::Incoming => format!("(a:Fact {{id: $id}})<-[e{rel}]-(b:Fact)"),
        };
        let cypher = format!(
            "MATCH {pattern} RETURN type(e), a.id, b.id AS far_id, e.status, e.body, b.id AS node_id, b.kind, b.status, b.body \
             ORDER BY type(e), b.id"
        );
        let mut conn = self.conn()?;
        let r = run(
            &mut conn,
            &cypher,
            vec![("id", s(id.as_str()))],
            "neighbours",
        )?;
        r.rows
            .iter()
            .map(|row| {
                let mut edge = edge_from(row, 0)?;
                if direction == Direction::Incoming {
                    // The query returned (near, far); an incoming edge runs far -> near.
                    std::mem::swap(&mut edge.from, &mut edge.to);
                }
                Ok(Neighbour {
                    edge,
                    node: node_from(row, 5)?,
                })
            })
            .collect()
    }

    fn path(&self, from: &Id, to: &Id, max_hops: usize) -> Result<Option<Vec<Id>>, GraphError> {
        if self.get_node(from)?.is_none() || self.get_node(to)?.is_none() {
            return Ok(None);
        }
        if from == to {
            return Ok(Some(vec![from.clone()]));
        }
        if max_hops == 0 {
            return Ok(None);
        }
        let bound = max_hops.min(MAX_TRAVERSAL_DEPTH);
        let cypher = format!(
            "MATCH p = ANY SHORTEST (a:Fact {{id: $from}})-[*1..{bound}]->(b:Fact {{id: $to}}) \
             RETURN [n IN nodes(p) | n.id]"
        );
        let mut conn = self.conn()?;
        let r = run(
            &mut conn,
            &cypher,
            vec![("from", s(from.as_str())), ("to", s(to.as_str()))],
            "path",
        )?;
        let Some(row) = r.rows.first() else {
            return Ok(None);
        };
        let Some(Value::List(items)) = row.first() else {
            return Err(invalid("path result", "expected a list of ids"));
        };
        items
            .iter()
            .map(|v| {
                v.as_string()
                    .ok_or_else(|| invalid("path result", "id is not a string"))
                    .and_then(|t| Id::new(t).map_err(|e| invalid("path id", e)))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(Some)
    }

    fn set_status(&self, key: &FactKey, status: Status) -> Result<(), GraphError> {
        let current = match key {
            FactKey::Node(id) => self.get_node(id)?.map(|n| n.body),
            FactKey::Edge(k) => self.get_edge(k)?.map(|e| e.body),
        };
        let Some(mut body) = current else {
            return Err(GraphError::NotFound {
                what: key.to_string(),
            });
        };
        body["envelope"]["status"] = status_str(status).into();
        let mut conn = self.conn()?;
        match key {
            FactKey::Node(id) => run(
                &mut conn,
                "MATCH (n:Fact {id: $id}) SET n.status = $status, n.body = $body",
                vec![
                    ("id", s(id.as_str())),
                    ("status", s(status_str(status))),
                    ("body", s(&body.to_string())),
                ],
                "set node status",
            ),
            FactKey::Edge(k) => run(
                &mut conn,
                &format!(
                    "MATCH (a:Fact {{id: $from}})-[e:{}]->(b:Fact {{id: $to}}) \
                     SET e.status = $status, e.body = $body",
                    k.kind.as_str()
                ),
                vec![
                    ("from", s(k.from.as_str())),
                    ("to", s(k.to.as_str())),
                    ("status", s(status_str(status))),
                    ("body", s(&body.to_string())),
                ],
                "set edge status",
            ),
        }
        .map(|_| ())
    }

    fn list_by_status(&self, status: Status) -> Result<Vec<StoredFact>, GraphError> {
        let mut conn = self.conn()?;
        let nodes = run(
            &mut conn,
            "MATCH (n:Fact {status: $s}) RETURN n.id, n.kind, n.status, n.body ORDER BY n.id",
            vec![("s", s(status_str(status)))],
            "list nodes",
        )?;
        let edges = run(
            &mut conn,
            "MATCH (a:Fact)-[e]->(b:Fact) WHERE e.status = $s \
             RETURN type(e), a.id, b.id, e.status, e.body ORDER BY type(e), a.id, b.id",
            vec![("s", s(status_str(status)))],
            "list edges",
        )?;
        let mut out = Vec::new();
        for row in &nodes.rows {
            out.push(StoredFact::Node(node_from(row, 0)?));
        }
        for row in &edges.rows {
            out.push(StoredFact::Edge(edge_from(row, 0)?));
        }
        Ok(out)
    }
}
