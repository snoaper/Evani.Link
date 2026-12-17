//! Check 6: every route in the router appears in `link/docs/API.md`, and every
//! route the document describes is in the router. Also every event type and
//! error code is documented.
//!
//! The document marks each route with a heading of the form
//! ``### `GET /v1/status` `` and each event with ``#### `link_state` ``.

use std::collections::BTreeSet;

use link_api::*;

fn api_md() -> String {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/API.md");
    std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn backticked_headings(doc: &str, prefix: &str) -> Vec<String> {
    doc.lines()
        .filter_map(|l| l.strip_prefix(prefix))
        .filter_map(|rest| {
            let rest = rest.trim().strip_prefix('`')?;
            Some(rest.split('`').next()?.trim().to_string())
        })
        .collect()
}

#[test]
fn check6_every_route_is_documented_and_every_documented_route_exists() {
    let doc = api_md();
    let documented: BTreeSet<String> = backticked_headings(&doc, "### ")
        .into_iter()
        .filter(|h| h.contains(" /v1/"))
        .collect();
    let routed: BTreeSet<String> = ROUTES.iter().map(|r| r.label()).collect();

    let undocumented: Vec<_> = routed.difference(&documented).collect();
    let unrouted: Vec<_> = documented.difference(&routed).collect();
    assert!(
        undocumented.is_empty(),
        "routes missing from docs/API.md: {undocumented:?}"
    );
    assert!(
        unrouted.is_empty(),
        "docs/API.md describes routes the router lacks: {unrouted:?}"
    );
    assert_eq!(documented.len(), ROUTES.len());
    eprintln!(
        "check 6: {} routes, router and docs/API.md agree",
        ROUTES.len()
    );
}

#[test]
fn every_event_type_and_error_code_is_documented() {
    let doc = api_md();
    let events: BTreeSet<String> = backticked_headings(&doc, "#### ").into_iter().collect();
    for kind in Event::KINDS {
        assert!(
            events.contains(kind),
            "event `{kind}` has no #### heading in docs/API.md"
        );
    }
    for code in ERROR_CODES {
        assert!(
            doc.contains(&format!("`{code}`")),
            "error code `{code}` is not in docs/API.md"
        );
    }
    for words in PathKind::ALL.map(|k| k.text()) {
        assert!(
            doc.contains(words),
            "path words {words:?} are not in docs/API.md"
        );
    }
}
