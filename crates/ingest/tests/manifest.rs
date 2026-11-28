//! S3.1: the declared architecture, read from docker-compose files and proto definitions.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::path::PathBuf;

use ingest::manifest::{declared, parse_compose, parse_proto};
use sre_core::{CallMode, EvidenceLocator, Fact, Source, Stage, Status, Timestamp};

const NOW: Timestamp = Timestamp(1_764_345_600_000);

#[test]
fn compose_services_and_their_environment_addresses_become_calls() {
    let compose = parse_compose(
        r#"
services:
  web:
    environment:
      - API_ADDR
      - PORT=8080
      - OTHER_ADDR=http://thirdparty:9000
  api:
    environment:
      DB_HOST: db
      PLAIN: value
  db: {}
  thirdparty: {}
"#,
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[], NOW);
    let names: BTreeSet<&str> = d.services.iter().map(|s| s.service.name.as_str()).collect();
    assert_eq!(names, BTreeSet::from(["web", "api", "db", "thirdparty"]));
    let edges: BTreeSet<(&str, &str)> = d
        .calls
        .iter()
        .map(|c| (c.calls.from.as_str(), c.calls.to.as_str()))
        .collect();
    assert_eq!(
        edges,
        BTreeSet::from([
            ("service:web", "service:api"),
            ("service:web", "service:thirdparty"),
            ("service:api", "service:db"),
        ])
    );
}

#[test]
fn every_fact_is_a_manifest_fact_with_evidence_and_an_honest_confidence() {
    let compose = parse_compose(
        "services:\n  a:\n    environment:\n      - B_ADDR\n      - C_ADDR=http://c:80\n  b: {}\n  c: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[], NOW);
    for s in &d.services {
        let e = s.service.envelope();
        assert_eq!(
            (e.source, e.stage, e.status),
            (Source::Manifest, Stage::Topology, Status::Proposed)
        );
        assert_eq!(e.evidence_ref.as_str(), s.evidence.id.as_str());
        assert_eq!(e.created_at, NOW);
        assert!(
            matches!(&s.evidence.locator, EvidenceLocator::Manifest { file, .. } if file == "compose.yaml")
        );
    }
    let by = |to: &str| d.calls.iter().find(|c| c.calls.to.as_str() == to).unwrap();
    // A target guessed from the variable's name is less certain than one the value names.
    let guessed = by("service:b");
    let named = by("service:c");
    assert!(guessed.calls.envelope.confidence.get() < named.calls.envelope.confidence.get());
    assert_eq!(guessed.calls.envelope.source, Source::Manifest);
    assert!(matches!(&guessed.evidence.locator,
        EvidenceLocator::Manifest { key, .. } if key == "services.a.environment.B_ADDR"));
    assert_eq!(named.calls.protocol, "http");
}

#[test]
fn proto_service_definitions_are_parsed_and_give_grpc_targets() {
    let proto = parse_proto(
        r#"
syntax = "proto3";
// service Fake { rpc Nope(A) returns (B) {} }
service PaymentService {
  rpc Charge(ChargeRequest) returns (ChargeResponse) {}
}
/* service Hidden { } */
service ProductCatalogService {
  rpc ListProducts(Empty) returns (ListProductsResponse) {}
  rpc GetProduct(GetProductRequest) returns (Product) {}
}
message ChargeRequest {}
"#,
        "demo.proto",
    )
    .unwrap();
    let names: Vec<&str> = proto.services.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(names, ["PaymentService", "ProductCatalogService"]);
    assert_eq!(proto.services[1].rpcs, ["ListProducts", "GetProduct"]);

    let compose = parse_compose(
        "services:\n  shop:\n    environment:\n      - PAYMENT_ADDR\n      - PRODUCT_CATALOG_ADDR\n      - CACHE_ADDR\n  payment: {}\n  product-catalog: {}\n  cache: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[proto], NOW);
    let proto_of = |to: &str| {
        d.calls
            .iter()
            .find(|c| c.calls.to.as_str() == to)
            .unwrap()
            .calls
            .protocol
            .clone()
    };
    assert_eq!(proto_of("service:payment"), "grpc");
    assert_eq!(proto_of("service:product-catalog"), "grpc");
    assert_eq!(
        proto_of("service:cache"),
        "unknown",
        "no proto, no scheme: not guessed"
    );
}

#[test]
fn a_queue_address_is_an_asynchronous_kafka_call() {
    let compose = parse_compose(
        "services:\n  producer:\n    environment:\n      - KAFKA_ADDR\n  kafka: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[], NOW);
    let c = &d.calls[0].calls;
    assert_eq!((c.protocol.as_str(), c.mode), ("kafka", CallMode::Async));
}

#[test]
fn services_in_several_files_are_merged_and_unknown_addresses_are_ignored() {
    let base = parse_compose(
        "services:\n  a:\n    environment:\n      - B_ADDR\n  b: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let layer = parse_compose(
        "services:\n  a:\n    environment:\n      - C_ADDR\n      - NOWHERE_ADDR\n      - OTEL_EXPORTER_OTLP_ENDPOINT=http://${COLLECTOR_HOST}:4318\n  c: {}\n",
        "compose.full.yaml",
    )
    .unwrap();
    let d = declared(&[base, layer], &[], NOW);
    assert_eq!(d.services.len(), 3, "a is one service, not two");
    let to: BTreeSet<&str> = d.calls.iter().map(|c| c.calls.to.as_str()).collect();
    assert_eq!(to, BTreeSet::from(["service:b", "service:c"]));
    // A call remembers which file declared it.
    let c = d
        .calls
        .iter()
        .find(|c| c.calls.to.as_str() == "service:c")
        .unwrap();
    assert!(
        matches!(&c.evidence.locator, EvidenceLocator::Manifest { file, .. } if file == "compose.full.yaml")
    );
}

#[test]
fn a_service_never_calls_itself_and_duplicates_collapse() {
    let compose = parse_compose(
        "services:\n  a:\n    environment:\n      - A_ADDR\n      - B_ADDR\n      - B_HOST\n  b: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[], NOW);
    assert_eq!(d.calls.len(), 1);
    assert_eq!(d.calls[0].calls.to.as_str(), "service:b");
}

#[test]
fn malformed_files_are_errors_that_name_the_file() {
    let e = parse_compose("services: [unclosed", "bad.yaml").unwrap_err();
    assert!(e.to_string().contains("bad.yaml"), "{e}");
    let e = parse_compose("version: '3'\n", "empty.yaml").unwrap_err();
    assert!(e.to_string().contains("no `services`"), "{e}");
    let e = parse_proto("service Broken {\n  rpc A(X) returns (Y) {}\n", "bad.proto").unwrap_err();
    assert!(e.to_string().contains("bad.proto"), "{e}");
}

fn fixture() -> PathBuf {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/otel-demo/repo");
    assert!(
        p.join("compose.yaml").exists(),
        "the demo repository is missing: run scripts/fetch-fixture.sh $(cat fixtures/otel-demo/COMMIT)"
    );
    p
}

#[test]
fn on_the_fixture_every_service_in_the_answer_key_is_found() {
    let repo = fixture();
    let read = |f: &str| std::fs::read_to_string(repo.join(f)).unwrap();
    let compose = [
        parse_compose(&read("compose.yaml"), "compose.yaml").unwrap(),
        parse_compose(&read("compose.full.yaml"), "compose.full.yaml").unwrap(),
    ];
    let protos = [parse_proto(&read("pb/demo.proto"), "pb/demo.proto").unwrap()];
    let d = declared(&compose, &protos, NOW);

    let key: serde_yaml_ng::Value = serde_yaml_ng::from_str(
        &std::fs::read_to_string(
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../fixtures/otel-demo/answer-key.yaml"),
        )
        .unwrap(),
    )
    .unwrap();
    let found: BTreeSet<String> = d.services.iter().map(|s| s.service.name.clone()).collect();
    for svc in key["services"].as_sequence().unwrap() {
        let name = svc.as_str().unwrap();
        assert!(
            found.contains(name),
            "answer-key service `{name}` not found; found {found:?}"
        );
    }
    // And the declared calls the manifests can show match the key's synchronous gRPC edges.
    let calls: BTreeSet<(String, String)> = d
        .calls
        .iter()
        .map(|c| {
            (
                c.calls
                    .from
                    .as_str()
                    .trim_start_matches("service:")
                    .to_owned(),
                c.calls
                    .to
                    .as_str()
                    .trim_start_matches("service:")
                    .to_owned(),
            )
        })
        .collect();
    for (from, to) in [
        ("frontend", "checkout"),
        ("checkout", "payment"),
        ("checkout", "cart"),
        ("checkout", "currency"),
        ("checkout", "product-catalog"),
        ("checkout", "shipping"),
        ("checkout", "email"),
        ("shipping", "quote"),
    ] {
        assert!(
            calls.contains(&(from.into(), to.into())),
            "{from} -> {to} not declared; got {calls:?}"
        );
    }
    // The queue: producer and both consumers reach kafka.
    for from in ["checkout", "accounting", "fraud-detection"] {
        assert!(
            calls.contains(&(from.into(), "kafka".into())),
            "{from} -> kafka"
        );
    }
    let payment = d
        .calls
        .iter()
        .find(|c| {
            c.calls.from.as_str() == "service:checkout" && c.calls.to.as_str() == "service:payment"
        })
        .unwrap();
    assert_eq!(payment.calls.protocol, "grpc");
    // Every fact cites a manifest file that exists in the repository.
    for c in &d.calls {
        let EvidenceLocator::Manifest { file, .. } = &c.evidence.locator else {
            panic!()
        };
        assert!(repo.join(file).exists(), "{file}");
    }
}

#[test]
fn two_entries_with_one_variable_name_do_not_share_evidence() {
    let compose = parse_compose(
        "services:\n  a:\n    environment:\n      - X_ADDR=b:1\n      - X_ADDR=c:1\n  b: {}\n  c: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[], NOW);
    assert_eq!(d.calls.len(), 2);
    let ids: BTreeSet<&str> = d.calls.iter().map(|c| c.evidence.id.as_str()).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
}

#[test]
fn yaml_merge_keys_are_applied() {
    let compose = parse_compose(
        "x-common: &common\n  environment:\n    - B_ADDR\nservices:\n  a:\n    <<: *common\n  b: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[], NOW);
    assert_eq!(d.calls.len(), 1);
    assert_eq!(d.calls[0].calls.to.as_str(), "service:b");
}

#[test]
fn a_service_named_with_underscores_is_matched() {
    let compose = parse_compose(
        "services:\n  a:\n    environment:\n      - PRODUCT_CATALOG_ADDR\n  product_catalog: {}\n",
        "compose.yaml",
    )
    .unwrap();
    assert_eq!(
        declared(&[compose], &[], NOW).calls[0].calls.to.as_str(),
        "service:product_catalog"
    );
}

#[test]
fn a_value_that_names_another_host_overrides_the_guess_from_the_name() {
    let compose = parse_compose(
        "services:\n  a:\n    environment:\n      - B_ADDR=external.example.com:80\n  b: {}\n",
        "compose.yaml",
    )
    .unwrap();
    assert!(declared(&[compose], &[], NOW).calls.is_empty());
}

#[test]
fn credentials_in_a_value_are_not_taken_for_the_host_and_are_not_kept() {
    let compose = parse_compose(
        "services:\n  a:\n    environment:\n      - B_URL=postgres://user:s3cretpass@b:5432/db\n  b: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let d = declared(&[compose], &[], NOW);
    assert_eq!(d.calls.len(), 1);
    assert!(!format!("{d:?}").contains("s3cretpass"));
}

#[test]
fn only_a_queue_service_or_scheme_makes_a_call_a_kafka_call() {
    let compose = parse_compose(
        "services:\n  a:\n    environment:\n      - KAFKA_BROKER_ADDR=http://broker:80\n  broker: {}\n",
        "compose.yaml",
    )
    .unwrap();
    let c = &declared(&[compose], &[], NOW).calls[0].calls;
    assert_eq!((c.protocol.as_str(), c.mode), ("http", CallMode::Sync));
}

#[test]
fn the_proto_reader_copes_with_tabs_and_statements_on_one_line() {
    let proto = parse_proto(
        "service\tA {\n\trpc\tX(Q) returns (R);\n}\nservice B { rpc Y(Q) returns (R); rpc Z(Q) returns (R) {} }\nservice C {}\nmessage M { string s = 1 [default = \"}\"]; }\nservice D { rpc W(Q) returns (R); }\n",
        "p.proto",
    )
    .unwrap();
    let got: Vec<(&str, Vec<&str>)> = proto
        .services
        .iter()
        .map(|s| (s.name.as_str(), s.rpcs.iter().map(String::as_str).collect()))
        .collect();
    assert_eq!(
        got,
        [
            ("A", vec!["X"]),
            ("B", vec!["Y", "Z"]),
            ("C", vec![]),
            ("D", vec!["W"])
        ]
    );
}
