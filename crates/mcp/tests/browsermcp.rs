//! Native browsermcp MCP server: initialize/tools/list/tools/call
//! round-trip against a fake browser session (no `npx`, no real
//! browser), plus honest errors when no browser is available.

use openproxy_mcp::browsermcp::{
    BROWSERMCP_TOOLS, BrowserBackend, BrowserMcpServer, Screenshot, smart_filter_text,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};

type CallLog = Arc<Mutex<Vec<String>>>;

#[derive(Default)]
struct FakeBrowser {
    calls: CallLog,
    url: String,
}

impl FakeBrowser {
    fn log(&self, entry: String) {
        self.calls.lock().unwrap().push(entry);
    }
    fn snapshot_text(&self) -> String {
        format!(
            "- Page URL: {}\n- Page Title: Fixture\n- heading \"Fixture\" [level=1]\n- textbox \"Name\" [ref=e1]\n- button \"Go\" [ref=e2]",
            self.url
        )
    }
}

impl BrowserBackend for FakeBrowser {
    fn navigate(&mut self, url: &str) -> Result<String, String> {
        self.log(format!("navigate:{url}"));
        self.url = url.to_string();
        Ok(format!("Navigated to {url}"))
    }
    fn snapshot(&mut self) -> Result<String, String> {
        self.log("snapshot".into());
        Ok(self.snapshot_text())
    }
    fn click(&mut self, element: Option<&str>, reference: &str) -> Result<String, String> {
        self.log(format!("click:{}:{reference}", element.unwrap_or("")));
        if reference == "e2" {
            Ok("Clicked \"Go\"".into())
        } else {
            Err(format!(
                "element ref \"{reference}\" not found on the page; take a fresh browser_snapshot"
            ))
        }
    }
    fn type_text(
        &mut self,
        _element: Option<&str>,
        reference: &str,
        text: &str,
        submit: bool,
    ) -> Result<String, String> {
        self.log(format!("type:{reference}:{text}:{submit}"));
        Ok(format!("Typed \"{text}\" into {reference}"))
    }
    fn screenshot(&mut self) -> Result<Screenshot, String> {
        self.log("screenshot".into());
        Ok(Screenshot {
            data: "iVBORw0KGgo=".into(),
            mime_type: "image/png".into(),
        })
    }
    fn console_logs(&mut self) -> Result<String, String> {
        Ok("[log] fixture ready".into())
    }
    fn wait(&mut self, seconds: f64) -> Result<String, String> {
        self.log(format!("wait:{seconds}"));
        Ok(format!("Waited {seconds} seconds"))
    }
    fn press_key(&mut self, key: &str) -> Result<String, String> {
        self.log(format!("key:{key}"));
        Ok(format!("Pressed {key}"))
    }
    fn go_back(&mut self) -> Result<String, String> {
        Err("no previous page in browser history".into())
    }
    fn go_forward(&mut self) -> Result<String, String> {
        Err("no next page in browser history".into())
    }
}

fn fake_server() -> (
    BrowserMcpServer<impl FnMut() -> Result<FakeBrowser, String>, FakeBrowser>,
    CallLog,
) {
    let calls = Arc::new(Mutex::new(Vec::new()));
    let calls2 = Arc::clone(&calls);
    let server = BrowserMcpServer::new(move || {
        Ok(FakeBrowser {
            calls: Arc::clone(&calls2),
            url: "about:blank".into(),
        })
    });
    (server, calls)
}

fn rpc(server: &mut impl FnMut(&Value) -> Option<Value>, msg: Value) -> Value {
    server(&msg).expect("request must get a reply")
}

#[test]
fn initialize_list_call_round_trip_without_npx() {
    let (mut server, calls) = fake_server();
    let mut handle = |m: &Value| server.handle(m);

    let init = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-03-26","capabilities":{},
            "clientInfo":{"name":"fixture","version":"0"}}}),
    );
    assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
    assert_eq!(init["result"]["serverInfo"]["name"], "browsermcp");
    assert!(init["result"]["capabilities"]["tools"].is_object());
    // Backend is lazy: initialize alone must not create a browser.
    assert!(calls.lock().unwrap().is_empty());

    // Notification: no reply.
    assert!(handle(&json!({"jsonrpc":"2.0","method":"notifications/initialized"})).is_none());

    let list = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}),
    );
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, BROWSERMCP_TOOLS);
    for tool in list["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["type"], "object", "tool {tool}");
        assert!(tool["description"].as_str().is_some_and(|d| !d.is_empty()));
    }
    assert!(
        calls.lock().unwrap().is_empty(),
        "tools/list must not need a browser"
    );

    let nav = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"browser_navigate","arguments":{"url":"example.com/fixture"}}}),
    );
    assert_eq!(nav["result"]["isError"], false);
    let text = nav["result"]["content"][0]["text"].as_str().unwrap();
    assert!(
        text.contains("Navigated to https://example.com/fixture"),
        "{text}"
    );
    assert!(text.contains("[ref=e2]"), "post-action snapshot: {text}");

    let click = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
            "name":"browser_click","arguments":{"element":"Go button","ref":"[ref=e2]"}}}),
    );
    assert_eq!(click["result"]["isError"], false, "{click}");

    let typed = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{
            "name":"browser_type","arguments":{"ref":"e1","text":"hello","submit":true}}}),
    );
    assert_eq!(typed["result"]["isError"], false, "{typed}");

    let shot = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{
            "name":"browser_screenshot","arguments":{}}}),
    );
    assert_eq!(shot["result"]["content"][1]["type"], "image");
    assert_eq!(shot["result"]["content"][1]["mimeType"], "image/png");
    assert_eq!(shot["result"]["content"][1]["data"], "iVBORw0KGgo=");

    let logs = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{
            "name":"browser_get_console_logs","arguments":{}}}),
    );
    assert!(
        logs["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("fixture ready")
    );

    for (id, name, args) in [
        (8, "browser_wait", json!({"time": 0.5})),
        (9, "browser_press_key", json!({"key": "Enter"})),
        (10, "browser_snapshot", json!({})),
    ] {
        let out = rpc(
            &mut handle,
            json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{
                "name":name,"arguments":args}}),
        );
        assert_eq!(out["result"]["isError"], false, "{name}: {out}");
    }

    // History errors are precise tool errors, not fake success.
    let back = rpc(
        &mut handle,
        json!({"jsonrpc":"2.0","id":11,"method":"tools/call","params":{
            "name":"browser_go_back","arguments":{}}}),
    );
    assert_eq!(back["result"]["isError"], true);
    assert!(
        back["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("no previous page")
    );

    let calls = calls.lock().unwrap();
    assert!(calls.contains(&"navigate:https://example.com/fixture".to_string()));
    assert!(calls.contains(&"click:Go button:e2".to_string()));
    assert!(calls.contains(&"type:e1:hello:true".to_string()));
    assert!(calls.contains(&"wait:0.5".to_string()));
    assert!(calls.contains(&"key:Enter".to_string()));
}

#[test]
fn no_browser_is_explicit_error_never_fake_success() {
    let mut server = BrowserMcpServer::new(|| {
        Err::<FakeBrowser, String>(
            "browsermcp requires a Chrome/Chromium browser: none found".into(),
        )
    });
    // initialize + tools/list still answer (oracle child starts
    // without the extension too).
    let init = server
        .handle(&json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}))
        .unwrap();
    assert!(init["result"]["serverInfo"].is_object());
    let list = server
        .handle(&json!({"jsonrpc":"2.0","id":2,"method":"tools/list"}))
        .unwrap();
    assert_eq!(list["result"]["tools"].as_array().unwrap().len(), 10);

    let call = server
        .handle(
            &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
            "name":"browser_navigate","arguments":{"url":"https://example.com"}}}),
        )
        .unwrap();
    assert_eq!(call["result"]["isError"], true);
    let text = call["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("Chrome/Chromium"), "{text}");
    assert!(!text.contains("npx"), "must not demand Node: {text}");
}

#[test]
fn protocol_and_argument_errors_are_precise() {
    let (mut server, _calls) = fake_server();

    let unknown_method = server
        .handle(&json!({"jsonrpc":"2.0","id":1,"method":"resources/list"}))
        .unwrap();
    assert_eq!(unknown_method["error"]["code"], -32601);

    let unknown_tool = server
        .handle(
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{
            "name":"browser_evaluate","arguments":{}}}),
        )
        .unwrap();
    assert_eq!(unknown_tool["result"]["isError"], true);
    assert!(
        unknown_tool["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("browser_navigate"),
        "unknown-tool error lists available tools"
    );

    for (name, args, needle) in [
        ("browser_navigate", json!({}), "\"url\""),
        ("browser_click", json!({}), "\"ref\""),
        ("browser_type", json!({"ref": "e1"}), "\"text\""),
        ("browser_wait", json!({"time": 9999}), "120"),
        ("browser_wait", json!({}), "\"time\""),
        ("browser_press_key", json!({"key": "  "}), "\"key\""),
    ] {
        let out = server
            .handle(
                &json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{
                "name":name,"arguments":args}}),
            )
            .unwrap();
        assert_eq!(out["result"]["isError"], true, "{name}: {out}");
        assert!(
            out["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains(needle),
            "{name}: {out}"
        );
    }

    // Stale ref: backend error surfaces verbatim.
    let stale = server
        .handle(
            &json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{
            "name":"browser_click","arguments":{"ref":"e99"}}}),
        )
        .unwrap();
    assert_eq!(stale["result"]["isError"], true);
    assert!(
        stale["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("fresh browser_snapshot")
    );

    // Ping + malformed + batch.
    let ping = server
        .handle(&json!({"jsonrpc":"2.0","id":"p","method":"ping"}))
        .unwrap();
    assert_eq!(ping["id"], "p");
    assert_eq!(ping["result"], json!({}));
    let malformed = server.handle(&json!("hello")).unwrap();
    assert_eq!(malformed["error"]["code"], -32600);
    let batch = server
        .handle(&json!([
            {"jsonrpc":"2.0","id":1,"method":"ping"},
            {"jsonrpc":"2.0","method":"notifications/initialized"}
        ]))
        .unwrap();
    assert_eq!(batch.as_array().unwrap().len(), 1);
}

#[test]
fn smart_filter_matches_oracle_bridge() {
    // Short text untouched.
    assert_eq!(
        smart_filter_text("- button \"Go\" [ref=e1]"),
        "- button \"Go\" [ref=e1]"
    );

    // Noise nodes dropped, repeated siblings collapsed, refs kept.
    let mut text = String::from("- generic\n- text: \"\"\n");
    for i in 0..40 {
        text.push_str(&format!(
            "- listitem \"item {i} with some padding text\" [ref=e{i}]\n"
        ));
    }
    text.push_str("- button \"Go\" [ref=e99]\n");
    let filtered = smart_filter_text(&text);
    assert!(!filtered.contains("- generic"), "{filtered}");
    assert!(
        filtered.contains("similar \"listitem\" items omitted"),
        "{filtered}"
    );
    assert!(filtered.contains("[ref=e0]") && filtered.contains("[ref=e39]"));
    assert!(
        !filtered.contains("[ref=e20]"),
        "middle collapsed: {filtered}"
    );
    assert!(filtered.contains("[ref=e99]"));

    // Hard truncation at 50k chars with the oracle notice.
    let big = format!("- text \"{}\"", "x".repeat(60_000));
    let filtered = smart_filter_text(&big);
    assert!(filtered.chars().count() < 51_000);
    assert!(filtered.contains("truncated"), "{filtered:.200}");
    assert!(filtered.contains("9router bridge"));
}
