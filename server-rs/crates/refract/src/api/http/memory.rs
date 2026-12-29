//! The dashboard memory route. It reads the Markdown files of the user memory and writes nothing.

use axum::Router;
use axum::response::Response;
use serde_json::{Value, json};

use crate::api::http::common::{
    DashboardState, NOTHING_MODIFIED, Req, api_error_unchanged, api_json_response, api_runtime,
    dashboard_route, handler, internal_server_error,
};
use crate::logging_setup::redact_text;
use crate::memory::{self, Entry, Scope};

/// `memory::list` hides a text that the privacy filter refuses. The redaction covers the `key=value` secrets that the
/// filter accepts.
fn entry_json(entry: &Entry) -> Value {
    json!({
        "id": entry.id,
        "kind": entry.kind.as_str(),
        "date": (!entry.date.is_empty()).then_some(&entry.date),
        "confidence": entry.confidence.as_str(),
        "title": redact_text(&entry.title),
        "reason": redact_text(&entry.reason),
        "pinned": entry.pinned,
    })
}

fn scope_json(scope: &Scope) -> Value {
    let entries = |entries: &[Entry]| entries.iter().map(entry_json).collect::<Vec<_>>();
    json!({
        "tier": scope.tier.as_str(),
        "key": scope.key,
        "root": scope.root,
        "active": entries(&scope.active),
        "superseded": entries(&scope.superseded),
        "unreadable": scope.unreadable,
        "error": scope.error,
    })
}

async fn get_memory(state: DashboardState, _request: Req) -> Response {
    let runtime = match api_runtime(&state) {
        Ok(runtime) => runtime,
        Err(response) => return response,
    };
    let home = runtime.config.home.clone();
    match tokio::task::spawn_blocking(move || memory::list(&home)).await {
        Ok(Ok(scopes)) => {
            let scopes: Vec<Value> = scopes.iter().map(scope_json).collect();
            api_json_response(&json!({"scopes": scopes}))
        }
        Ok(Err(error)) => api_error_unchanged(
            &format!("Cannot read the memory files: {error}"),
            500,
            "memory_unreadable",
            NOTHING_MODIFIED,
        ),
        Err(_) => internal_server_error(),
    }
}

pub fn memory_routes(state: &DashboardState) -> Router {
    Router::new().route(
        "/dashboard/api/memory",
        dashboard_route(state, true, vec![("GET", handler(get_memory))]),
    )
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use serde_json::{Value, json};

    use crate::api::http::test_fixture::{Fixture, json_of};

    fn put(home: &Path, name: &str, text: &str) {
        let path = home.join("memory").join(name);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn ids(entries: &Value) -> Vec<&str> {
        let entries = entries.as_array().unwrap().iter();
        entries.map(|entry| entry["id"].as_str().unwrap()).collect()
    }

    async fn scopes(fixture: &Fixture) -> Vec<Value> {
        let reply = fixture.get("/dashboard/api/memory").await;
        assert_eq!(reply.status, 200, "{}", reply.body);
        json_of(&reply)["scopes"].as_array().unwrap().clone()
    }

    #[tokio::test]
    async fn an_absent_store_gives_an_empty_global_scope_and_creates_nothing() {
        let fixture = Fixture::start().await;
        assert_eq!(
            scopes(&fixture).await,
            [json!({
                "tier": "global", "key": "", "root": "", "active": [], "superseded": [],
                "unreadable": [], "error": null,
            })]
        );
        assert!(!fixture.harness.home.join("memory").exists());
    }

    #[tokio::test]
    async fn the_scopes_list_active_superseded_and_unreadable_sections() {
        let fixture = Fixture::start().await;
        let home = &fixture.harness.home;
        put(
            home,
            "global/memory.md",
            "# Global Memory\n\n## M-0001: Old\n\n- Date: 2026-12-01\n\nReason: Why.\n\n\
             ## M-0002: New\n\n- Kind: style\n- Date: 2026-12-02\n- Confidence: inferred\n\n\
             ## M-0003: Pinned\n\n- Date: 2026-11-01\n- Pinned: yes\n\n\
             ## M-0004: Retired\n\n- Status: superseded\n\n\
             ## Bad kind\n\n- Kind: rule\n\n\
             ## person@example.com\n\n- Kind: rule\n",
        );
        put(
            home,
            "global/history.md",
            "## M-0005: First\n\n## M-0006: Last\n\n## M-0001: Old\n",
        );
        put(
            home,
            "projects/zeta-1/memory.md",
            "# P\n\n<!-- root: /work/zeta -->\n\n## By hand\n\nBearer abcdefghijklmnop1234567890\n",
        );
        put(
            home,
            "projects/alpha-1/history.md",
            "<!-- root: /work/alpha -->\n\n## M-0007: Gone\n",
        );
        put(home, "projects/empty-1/memory.md", "# Nothing\n");

        let found = scopes(&fixture).await;
        let names: Vec<_> = found
            .iter()
            .map(|scope| {
                (
                    scope["tier"].as_str().unwrap(),
                    scope["root"].as_str().unwrap(),
                )
            })
            .collect();
        assert_eq!(
            names,
            [
                ("global", ""),
                ("project", "/work/alpha"),
                ("project", "/work/zeta")
            ]
        );

        let global = &found[0];
        assert_eq!(ids(&global["active"]), ["M-0003", "M-0002", "M-0001"]);
        // The entry that both files hold is active, so it is not in the history too.
        assert_eq!(ids(&global["superseded"]), ["M-0006", "M-0005", "M-0004"]);
        assert_eq!(
            global["unreadable"],
            json!(["Bad kind", "(hidden by the privacy filter)"])
        );
        assert_eq!(
            global["active"][2],
            json!({
                "id": "M-0001", "kind": "preference", "date": "2026-12-01", "confidence": "stated",
                "title": "Old", "reason": "Why.", "pinned": false,
            })
        );
        assert_eq!(global["active"][1]["confidence"], "inferred");

        let by_hand = &found[2]["active"][0];
        assert_eq!(
            (&by_hand["title"], &by_hand["date"]),
            (&json!("By hand"), &Value::Null)
        );
        assert!(
            !by_hand["reason"]
                .as_str()
                .unwrap()
                .contains("abcdefghijklmnop")
        );
    }

    #[tokio::test]
    async fn an_entry_text_that_the_privacy_filter_refuses_is_hidden() {
        let fixture = Fixture::start().await;
        let token = format!("ghp_{}", "AB12".repeat(5));
        put(
            &fixture.harness.home,
            "global/memory.md",
            &format!(
                "## M-0001: Deploy with {token}\n\n- Date: person@example.com\n\nReason: Ask person@example.com.\n\n\
                 ## M-0002: Fine\n\n- Date: 2026-12-01\n\nReason: Set password: topsecret first.\n"
            ),
        );
        put(
            &fixture.harness.home,
            "global/history.md",
            &format!("## M-0003: Old {token}\n"),
        );
        let global = &scopes(&fixture).await[0];
        let hidden = "(hidden by the privacy filter)";
        let entry = |id: &str| {
            let both = [&global["active"], &global["superseded"]];
            let mut entries = both.iter().flat_map(|list| list.as_array().unwrap());
            entries.find(|entry| entry["id"] == id).unwrap()
        };
        for field in ["title", "date", "reason"] {
            assert_eq!(entry("M-0001")[field], hidden, "{field}");
        }
        assert_eq!(entry("M-0003")["title"], hidden);
        // The filter accepts this text, and the redaction still covers the value.
        assert_eq!(entry("M-0002")["title"], "Fine");
        assert_eq!(entry("M-0002")["reason"], "Set password: [REDACTED] first.");
    }

    #[tokio::test]
    async fn a_file_that_cannot_be_read_fails_its_scope_only() {
        let fixture = Fixture::start().await;
        let home = &fixture.harness.home;
        // A directory in the place of the file makes the read fail on each system.
        std::fs::create_dir_all(home.join("memory/projects/bad-1/memory.md")).unwrap();
        put(home, "global/memory.md", "## M-0001: Fine\n");
        let found = scopes(&fixture).await;
        assert_eq!(ids(&found[0]["active"]), ["M-0001"]);
        assert_eq!(found[1]["key"], "bad-1");
        let error = found[1]["error"].as_str().unwrap();
        assert!(error.starts_with("cannot read memory.md: "), "{error}");
    }
}
