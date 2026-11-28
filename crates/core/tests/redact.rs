//! S0.8 / R12: secrets are redacted before text reaches a log or a model.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sre_core::redact::Redactor;

// Obviously fake values in the shapes real ones take.
const OPENAI_KEY: &str = "sk-proj-FAKEFAKEFAKEFAKEFAKE1234567890abcdefXYZ";
const MISTRAL_KEY: &str = "Zq9XfAKEmistralKEY0123456789abcdEFghij"; // no prefix: only exact match can find it
const PEM: &str = "-----BEGIN RSA PRIVATE KEY-----\nMIIFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE0123456789\nabcdefFAKEFAKEFAKEFAKEFAKE9876543210\n-----END RSA PRIVATE KEY-----";

fn assert_clean(output: &str, forbidden: &[&str]) {
    for f in forbidden {
        assert!(!output.contains(f), "`{f}` survived redaction in: {output}");
    }
}

#[test]
fn a_private_key_block_is_removed_entirely() {
    let text = format!("config loaded\n{PEM}\ndone");
    let out = Redactor::standard().redact(&text);
    assert_clean(
        &out,
        &[
            "MIIFAKE",
            "abcdefFAKE",
            "BEGIN RSA PRIVATE KEY",
            "END RSA PRIVATE KEY",
        ],
    );
    assert!(
        out.contains("config loaded") && out.contains("done"),
        "surrounding text must stay: {out}"
    );
}

#[test]
fn a_private_key_block_inside_json_is_removed_and_the_json_stays_valid() {
    let json = serde_json::json!({"excerpt": PEM, "other": "fine"}).to_string();
    assert!(
        json.contains("\\n"),
        "the block is JSON-escaped in this form"
    );
    let out = Redactor::standard().redact(&json);
    assert_clean(&out, &["MIIFAKE", "abcdefFAKE", "PRIVATE KEY"]);
    let back: serde_json::Value = serde_json::from_str(&out).expect("still valid JSON");
    assert_eq!(back["other"], "fine");
}

#[test]
fn other_private_key_flavours_are_removed_too() {
    for label in [
        "PRIVATE KEY",
        "EC PRIVATE KEY",
        "OPENSSH PRIVATE KEY",
        "ENCRYPTED PRIVATE KEY",
        "PGP PRIVATE KEY BLOCK",
    ] {
        let block = format!("-----BEGIN {label}-----\nSECRETBODYSECRETBODY\n-----END {label}-----");
        let out = Redactor::standard().redact(&format!("a {block} b"));
        assert_clean(&out, &["SECRETBODY"]);
    }
}

#[test]
fn well_known_token_shapes_are_redacted_without_being_told_about_them() {
    let cases = [
        OPENAI_KEY.to_owned(),
        "sk-ant-api03-FAKEFAKEFAKEFAKEFAKEFAKEFAKE".to_owned(),
        "AKIAFAKEFAKEFAKE1234".to_owned(),
        "ghp_FAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE12".to_owned(),
        "xoxb-1234567890-FAKEFAKEFAKE".to_owned(),
        "AIzaFAKEFAKEFAKEFAKEFAKEFAKEFAKEFAKE1234".to_owned(),
        "eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiJmYWtlIn0.FAKEFAKESIGNATURE".to_owned(),
    ];
    for secret in cases {
        let out = Redactor::standard().redact(&format!("calling with {secret} now"));
        assert_clean(&out, &[&secret]);
        assert!(
            out.starts_with("calling with ") && out.ends_with(" now"),
            "{out}"
        );
    }
}

#[test]
fn authorization_headers_and_secret_assignments_lose_their_values_but_keep_their_names() {
    let r = Redactor::standard();
    let out = r.redact("Authorization: Bearer abcDEF0123456789abcDEF0123456789");
    assert_clean(&out, &["abcDEF0123456789"]);
    let out = r.redact("OPENAI_API_KEY=superSecretValue12345 and password: \"hunter2hunter2\" and api_key = 'k3y-v4lue-0000'");
    assert_clean(
        &out,
        &["superSecretValue12345", "hunter2hunter2", "k3y-v4lue-0000"],
    );
    assert!(
        out.contains("OPENAI_API_KEY"),
        "the variable name is useful and not secret: {out}"
    );
    assert!(out.contains("password"), "{out}");
}

#[test]
fn a_configured_key_is_redacted_wherever_it_appears_even_with_no_recognisable_shape() {
    let r = Redactor::standard().with_secret(MISTRAL_KEY);
    for text in [
        format!("key is {MISTRAL_KEY}"),
        format!("https://api.example.com/v1?auth={MISTRAL_KEY}&x=1"),
        format!("{{\"k\":\"{MISTRAL_KEY}\"}}"),
        format!("{MISTRAL_KEY}{MISTRAL_KEY}"),
    ] {
        assert_clean(&r.redact(&text), &[MISTRAL_KEY, &MISTRAL_KEY[..10]]);
    }
    // Without being told about it, a bare key of this shape cannot be recognised.
    assert!(
        Redactor::standard()
            .redact(MISTRAL_KEY)
            .contains(MISTRAL_KEY)
    );
}

#[test]
fn redaction_leaks_no_fragment_of_the_secret() {
    let out = Redactor::standard()
        .with_secret(MISTRAL_KEY)
        .redact(&format!("{OPENAI_KEY} and {MISTRAL_KEY}"));
    for secret in [OPENAI_KEY, MISTRAL_KEY] {
        assert_clean(&out, &[&secret[..6], &secret[secret.len() - 4..]]);
    }
}

#[test]
fn very_short_configured_values_are_ignored_rather_than_mangling_ordinary_text() {
    let r = Redactor::standard()
        .with_secret("abc")
        .with_secret("   ")
        .with_secret("");
    assert_eq!(r.redact("abc def abc"), "abc def abc");
}

#[test]
fn ordinary_text_numbers_and_code_are_left_alone() {
    let r = Redactor::standard();
    for text in [
        "The checkout service calls payment over gRPC with a 5 s timeout.",
        "input_tokens=9800 output_tokens=1200 max_tokens: 100",
        "let token_count = 5; // retries: 3",
        "trace 4bf92f3577b34da6a3ce929d0e0e4736 span 00f067aa0ba902b7",
        "src/checkout/main.go:120-130",
    ] {
        assert_eq!(r.redact(text), text);
    }
}

#[test]
fn redacting_twice_changes_nothing_more() {
    let r = Redactor::standard().with_secret(MISTRAL_KEY);
    let once = r.redact(&format!(
        "{OPENAI_KEY} {PEM} {MISTRAL_KEY} password=hunter2hunter2"
    ));
    assert_eq!(r.redact(&once), once);
}

#[test]
fn text_for_a_model_can_only_be_made_by_redacting() {
    let r = Redactor::standard().with_secret(MISTRAL_KEY);
    let safe = r.redact_text(&format!("source says {MISTRAL_KEY}\n{PEM}"));
    assert_clean(safe.as_str(), &[MISTRAL_KEY, "MIIFAKE"]);
    assert_clean(&safe.to_string(), &[MISTRAL_KEY, "MIIFAKE"]);
    assert_clean(&safe.into_string(), &[MISTRAL_KEY, "MIIFAKE"]);
}

#[test]
fn a_truncated_private_key_is_removed_but_the_text_after_it_is_kept() {
    // A log line cut off mid-key has a header and no end marker.
    let r = Redactor::standard();
    let out = r.redact("before\n-----BEGIN PRIVATE KEY-----\nMII_FAKE.BODY*abcd\nzzzzFAKEzzzz0123\n\nThe rest of the document follows here.");
    assert_clean(&out, &["MII_FAKE", "zzzzFAKE", "BEGIN PRIVATE KEY"]);
    assert!(out.starts_with("before\n"), "{out}");
    assert!(
        out.ends_with("The rest of the document follows here."),
        "prose after the key must survive: {out}"
    );
    // JSON-escaped form too.
    let escaped =
        r.redact(r#"{"log":"-----BEGIN PRIVATE KEY-----\nMII_FAKE.BODY*abcd\nzzzzFAKEzzzz0123"}"#);
    assert_clean(&escaped, &["MII_FAKE", "zzzzFAKE"]);
    // Bounded: a header followed by a long run of ordinary lines does not eat the whole document.
    let long = format!(
        "-----BEGIN PRIVATE KEY-----\n{}",
        "word and more words\n".repeat(2000)
    );
    assert!(
        r.redact(&long).len() > long.len() / 2,
        "an unterminated header must not swallow the document"
    );
}

#[test]
fn credentials_in_connection_strings_are_removed() {
    let r = Redactor::standard();
    for url in [
        "postgres://app:s3cretpassw0rd@db.internal:5432/orders",
        "amqps://user:hunter2hunter2@mq.example.com/vhost",
        "https://bot:ghFAKEtoken1234@example.com/x",
    ] {
        let out = r.redact(&format!("connecting to {url} now"));
        assert_clean(
            &out,
            &["s3cretpassw0rd", "hunter2hunter2", "ghFAKEtoken1234"],
        );
        assert!(
            out.contains("://"),
            "the scheme and host stay for diagnosis: {out}"
        );
    }
    assert_eq!(
        r.redact("see https://example.com/docs and postgres://db.internal/orders"),
        "see https://example.com/docs and postgres://db.internal/orders"
    );
}

#[test]
fn short_passwords_and_passwords_with_punctuation_are_removed() {
    let r = Redactor::standard();
    for text in [
        "password: hunter2",
        "PASSWORD=abc1234",
        "passwd = abcd,efghijkl and more",
        "db_password=abcd\"efghijkl",
    ] {
        let out = r.redact(text);
        assert_clean(&out, &["hunter2", "abc1234", "abcd", "efghijkl"]);
    }
    assert_eq!(
        r.redact("a password is required here"),
        "a password is required here"
    );
}

#[test]
fn locate_finds_where_secrets_are_without_returning_them() {
    let text = format!("a = 1\nkey: {OPENAI_KEY}\n{PEM}\nend");
    let spans = Redactor::standard().locate(&text);
    let kinds: Vec<&str> = spans.iter().map(|s| s.kind).collect();
    assert!(
        kinds.contains(&"api-key") && kinds.contains(&"private-key"),
        "{kinds:?}"
    );
    // Each span covers the secret in the original text.
    let key = spans.iter().find(|s| s.kind == "api-key").unwrap();
    assert!(text[key.start..key.end].contains("FAKEFAKE"));
    let pem = spans.iter().find(|s| s.kind == "private-key").unwrap();
    assert!(text[pem.start..pem.end].starts_with("-----BEGIN RSA PRIVATE KEY"));
    // Clean text has none, and a registered key with no recognisable shape is found too.
    assert!(
        Redactor::standard()
            .locate("fn main() { println!(\"hi\"); }")
            .is_empty()
    );
    let found = Redactor::standard()
        .with_secret(MISTRAL_KEY)
        .locate(&format!("x {MISTRAL_KEY} y"));
    assert_eq!(found.len(), 1);
    assert_eq!(
        &format!("x {MISTRAL_KEY} y")[found[0].start..found[0].end],
        MISTRAL_KEY
    );
    // The output type carries ranges and kinds only.
    assert!(!format!("{spans:?}").contains("FAKEFAKEFAKE"));
}
