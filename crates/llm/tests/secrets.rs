//! Keys at rest: Fernet with an `enc:v1:` prefix and a secret from the environment, the format the
//! owner's `fmea-automation` repository uses, so the two read each other's values.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use llm::secrets::{PREFIX, SecretError, Storage, Vault};

// Made by the original Python implementation (`cryptography.fernet.Fernet`), not by this crate.
const PY_KEY: &str = "kULvtu-jk5jYzzWuUZYrQGzAl6YC8Y12k0aXNUQ-Xc8=";
const PY_VALUE: &str = "enc:v1:gAAAAABrDR57bOQxosNi-HN5T3_5AZ5LrraHQFzKK8XxHS121980sfu0XRlaqxVYr12L91PRKgZYasdkfRCKdDlc44LQK1TkGyLK0SLxdMOGduCoy7UMVcU=";
const PLAIN: &str = "sk-test-key-1234567890abcd";

#[test]
fn it_reads_a_value_the_python_implementation_encrypted() {
    let v = Vault::new(Some(PY_KEY)).unwrap();
    assert_eq!(v.decrypt(PY_VALUE).unwrap(), PLAIN);
}

#[test]
fn what_it_encrypts_the_python_implementation_format_can_be_read_back_and_is_not_plain() {
    let v = Vault::new(Some(PY_KEY)).unwrap();
    let stored = v.encrypt(PLAIN).unwrap();
    assert!(stored.starts_with(PREFIX), "{stored}");
    assert!(!stored.contains(PLAIN));
    assert_eq!(v.decrypt(&stored).unwrap(), PLAIN);
    // Fernet adds a random IV: the same key encrypts to a different token each time.
    assert_ne!(stored, v.encrypt(PLAIN).unwrap());
}

#[test]
fn without_a_secret_key_a_value_is_stored_as_it_is_and_the_vault_says_so() {
    for none in [None, Some(""), Some("   ")] {
        let v = Vault::new(none).unwrap();
        assert_eq!(v.storage(), Storage::Plaintext);
        assert_eq!(v.encrypt(PLAIN).unwrap(), PLAIN);
        assert_eq!(
            v.decrypt(PLAIN).unwrap(),
            PLAIN,
            "a plain value passes through"
        );
    }
    assert_eq!(
        Vault::new(Some(PY_KEY)).unwrap().storage(),
        Storage::Encrypted
    );
}

#[test]
fn an_encrypted_value_cannot_be_opened_without_the_secret_or_with_another_one() {
    let none = Vault::new(None).unwrap();
    assert!(matches!(
        none.decrypt(PY_VALUE),
        Err(SecretError::NoSecretKey)
    ));
    let other = Vault::new(Some(&Vault::generate_key())).unwrap();
    assert!(matches!(
        other.decrypt(PY_VALUE),
        Err(SecretError::WrongSecretKey)
    ));
    // A damaged token is the same failure, never a panic.
    let v = Vault::new(Some(PY_KEY)).unwrap();
    assert!(v.decrypt("enc:v1:not-a-token").is_err());
}

#[test]
fn a_secret_key_that_is_not_a_fernet_key_is_refused_without_echoing_it() {
    let err = Vault::new(Some("definitely-not-a-key-1234")).err().unwrap();
    assert!(matches!(err, SecretError::InvalidSecretKey));
    assert!(!err.to_string().contains("definitely-not-a-key"), "{err}");
    assert!(err.to_string().contains("WORKBENCH_SECRET_KEY"), "{err}");
}

#[test]
fn a_generated_key_works_and_the_vault_never_prints_its_secret() {
    let k = Vault::generate_key();
    assert_eq!(k.len(), 44, "a Fernet key is 32 bytes in url-safe base64");
    let v = Vault::new(Some(&k)).unwrap();
    assert_eq!(v.decrypt(&v.encrypt("abc").unwrap()).unwrap(), "abc");
    let shown = format!("{v:?}");
    assert!(!shown.contains(&k), "{shown}");
}
