//! Model settings in the operational store: stored keys (already encrypted by the caller), the last
//! check of each key, and a project's model configuration (R17).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use llm::config::ProviderId;
use pipeline::settings::{
    KeyCheck, delete_key, get_check, get_model_config, put_check, put_key, set_model_config,
    stored_keys,
};
use pipeline::store::{MIGRATIONS, StoreFiles, open_with};
use rusqlite::Connection;
use tempfile::TempDir;

fn store() -> (TempDir, Connection) {
    let dir = TempDir::new().unwrap();
    let c = open_with(
        &StoreFiles {
            db: &dir.path().join("w.db"),
            graph: None,
            backup_dir: &dir.path().join("b"),
        },
        MIGRATIONS,
        "20261130T000000Z",
    )
    .unwrap();
    for p in ["p1", "p2"] {
        c.execute(
            "INSERT INTO projects (id, name, created_at) VALUES (?1, ?1, 1)",
            [p],
        )
        .unwrap();
    }
    (dir, c)
}

#[test]
fn a_stored_key_is_kept_replaced_and_removed_per_provider() {
    let (_d, c) = store();
    assert!(stored_keys(&c).unwrap().is_empty());
    put_key(&c, ProviderId::OpenAi, "enc:v1:aaa", 1).unwrap();
    put_key(&c, ProviderId::Mistral, "enc:v1:bbb", 2).unwrap();
    put_key(&c, ProviderId::OpenAi, "enc:v1:ccc", 3).unwrap(); // typing a new one replaces it
    let keys = stored_keys(&c).unwrap();
    assert_eq!(
        keys,
        vec![
            (ProviderId::OpenAi, "enc:v1:ccc".to_owned()),
            (ProviderId::Mistral, "enc:v1:bbb".to_owned())
        ]
    );
    assert!(delete_key(&c, ProviderId::OpenAi).unwrap());
    assert!(
        !delete_key(&c, ProviderId::OpenAi).unwrap(),
        "nothing left to remove"
    );
    assert_eq!(stored_keys(&c).unwrap().len(), 1);
}

#[test]
fn a_check_result_belongs_to_the_key_it_was_made_for() {
    let (_d, c) = store();
    assert_eq!(get_check(&c, ProviderId::OpenAi).unwrap(), None);
    put_check(&c, ProviderId::OpenAi, "abc123def456", "valid", 10).unwrap();
    assert_eq!(
        get_check(&c, ProviderId::OpenAi).unwrap(),
        Some(KeyCheck {
            key_id: "abc123def456".into(),
            status: "valid".into(),
            checked_at: 10
        })
    );
    put_check(&c, ProviderId::OpenAi, "zzz999zzz999", "invalid", 20).unwrap();
    assert_eq!(
        get_check(&c, ProviderId::OpenAi).unwrap().unwrap().status,
        "invalid"
    );
    assert!(
        put_check(&c, ProviderId::OpenAi, "x", "great", 1).is_err(),
        "only the three answers"
    );
}

#[test]
fn a_project_has_its_own_model_configuration() {
    let (_d, c) = store();
    assert_eq!(get_model_config(&c, "p1").unwrap(), None);
    set_model_config(
        &c,
        "p1",
        r#"{"default":{"provider":"openai","model":"gpt-4o"}}"#,
        5,
    )
    .unwrap();
    set_model_config(
        &c,
        "p2",
        r#"{"default":{"provider":"mistral","model":"mistral-small-latest"}}"#,
        6,
    )
    .unwrap();
    assert!(
        get_model_config(&c, "p1")
            .unwrap()
            .unwrap()
            .contains("gpt-4o")
    );
    assert!(
        get_model_config(&c, "p2")
            .unwrap()
            .unwrap()
            .contains("mistral")
    );
    set_model_config(
        &c,
        "p1",
        r#"{"default":{"provider":"openai","model":"gpt-4o-mini"}}"#,
        7,
    )
    .unwrap();
    assert!(
        get_model_config(&c, "p1")
            .unwrap()
            .unwrap()
            .contains("gpt-4o-mini")
    );
    assert!(
        set_model_config(&c, "ghost", "{}", 1).is_err(),
        "no such project"
    );
}
