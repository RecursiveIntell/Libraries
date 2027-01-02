//! Several calls at once, against a model server that answers when told to.
#![allow(clippy::expect_used)]

use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

/// A model request that waits for its answer.
struct Request {
    prompt: String,
    stream: TcpStream,
}

impl Request {
    fn answer(mut self, text: &str) {
        let body = json!({"response": text, "done": true}).to_string();
        // Whoever asked may have been cancelled meanwhile.
        let _ = write!(
            self.stream,
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
    }
}

/// Start a model server. Its requests come out of the channel.
fn model() -> (String, Receiver<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let (requests, received) = channel();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut reader = BufReader::new(stream.unwrap());
            let mut length = 0;
            loop {
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                if line.trim().is_empty() {
                    break;
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let body: Value = serde_json::from_slice(&body).unwrap();
            let request = Request {
                prompt: body["prompt"].as_str().unwrap().to_string(),
                stream: reader.into_inner(),
            };
            if requests.send(request).is_err() {
                return;
            }
        }
    });
    (url, received)
}

fn next(requests: &Receiver<Request>) -> Request {
    requests
        .recv_timeout(Duration::from_secs(20))
        .expect("the model is asked")
}

/// A server whose calls don't wait for each other.
struct Server {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    answers: Vec<Value>,
    id: u64,
}

impl Server {
    fn new(args: &[&str]) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-graph-mcp"))
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        let mut server = Self {
            child,
            input,
            output,
            answers: Vec::new(),
            id: 0,
        };
        let hello = server.request(
            "initialize",
            json!({"protocolVersion": "2024-11-05", "capabilities": {},
                   "clientInfo": {"name": "test", "version": "1"}}),
        );
        server.answer(hello);
        server.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized", "params": {}}));
        server
    }

    fn send(&mut self, message: Value) {
        writeln!(self.input, "{message}").unwrap();
        self.input.flush().unwrap();
    }

    fn request(&mut self, method: &str, params: Value) -> u64 {
        self.id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params}));
        self.id
    }

    /// Make a call without waiting for the answer.
    fn start(&mut self, tool: &str, arguments: Value) -> u64 {
        self.request("tools/call", json!({"name": tool, "arguments": arguments}))
    }

    fn answer(&mut self, id: u64) -> Value {
        loop {
            if let Some(found) = self.answers.iter().position(|answer| answer["id"] == id) {
                let answer = self.answers.swap_remove(found);
                return answer["result"]["structuredContent"].clone();
            }
            let mut line = String::new();
            assert_ne!(self.output.read_line(&mut line).unwrap(), 0, "server ended");
            self.answers.push(serde_json::from_str(&line).unwrap());
        }
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Value {
        let id = self.start(tool, arguments);
        self.answer(id)
    }

    /// Register a graph with one model call.
    fn create_ask(&mut self, prompt: &str) {
        let created = self.call(
            "graph_create",
            json!({"spec": {"name": "ask", "entry": "ask",
                "nodes": [{"id": "ask", "type": "llm", "prompt": prompt}],
                "edges": [{"from": "ask", "to": "END"}]}}),
        );
        assert_eq!(created["ok"], true, "{created}");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn a_running_graph_can_be_checked_and_cancelled_and_others_can_run() {
    let (url, requests) = model();
    let mut server = Server::new(&["--base-url", &url]);
    server.create_ask("{input}");

    // More than the server has threads for.
    let waiting: Vec<u64> = (0..6)
        .map(|n| server.start("graph_execute", json!({"graph_id": "ask", "input": n})))
        .collect();
    let asked: Vec<Request> = waiting.iter().map(|_| next(&requests)).collect();

    let start = Instant::now();
    let runs = server.call("graph_status", json!({"resource": "run"}));
    assert!(start.elapsed() < Duration::from_secs(10));
    let runs = runs["data"]["runs"].as_array().unwrap().clone();
    assert_eq!(runs.len(), 6);
    assert!(runs.iter().all(|run| run["status"] == "running"));

    let run_id = &runs[0]["run_id"];
    let waited = server.start("graph_run_wait", json!({"run_id": run_id}));
    let cancelled = server.call("graph_run_cancel", json!({"run_id": run_id}));
    assert_eq!(cancelled["data"]["status"], "cancellation_requested");
    assert_eq!(server.answer(waited)["data"]["status"], "cancelled");

    for request in asked {
        request.answer("done");
    }
    let mut statuses: Vec<String> = waiting
        .iter()
        .map(|id| server.answer(*id)["data"]["status"].to_string())
        .collect();
    statuses.sort();
    assert_eq!(
        statuses
            .iter()
            .filter(|status| *status == "\"completed\"")
            .count(),
        5,
        "{statuses:?}"
    );
}

#[test]
fn two_calls_with_one_idempotency_key_share_one_run() {
    let (url, requests) = model();
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let mut server = Server::new(&["--base-url", &url, "--data-dir", data_dir.to_str().unwrap()]);
    server.create_ask("{input}");
    let arguments =
        |input: &str| json!({"graph_id": "ask", "input": input, "idempotency_key": "k"});

    let first = server.start("graph_execute", arguments("same"));
    let asked = next(&requests);
    let second = server.start("graph_execute", arguments("same"));
    let other = server.call("graph_execute", arguments("other"));
    assert_eq!(other["error_code"], "IDEMPOTENCY_CONFLICT");
    let other = server.call("graph_run_start", arguments("same"));
    assert_eq!(other["error_code"], "IDEMPOTENCY_CONFLICT");

    asked.answer("yes");
    let (first, second) = (server.answer(first), server.answer(second));

    assert_eq!(first["data"]["status"], "completed", "{first}");
    assert_eq!(first["run_id"], second["run_id"]);
    assert!(requests.try_recv().is_err(), "the model was asked once");
    // Afterwards the saved answer is given.
    let third = server.call("graph_execute", arguments("same"));
    assert_eq!(third["run_id"], first["run_id"]);
}

#[test]
fn text_that_mentions_a_placeholder_reaches_the_model_as_it_is() {
    let (url, requests) = model();
    let mut server = Server::new(&["--base-url", &url]);
    server.create_ask("Review this: {input}");

    let call = server.start(
        "graph_execute",
        json!({"graph_id": "ask", "input": "format!(\"{input}\")"}),
    );
    let asked = next(&requests);

    assert_eq!(asked.prompt, r#"Review this: "format!(\"{input}\")""#);
    asked.answer("fine");
    assert_eq!(server.answer(call)["data"]["success"], true);
}

#[test]
fn a_format_step_does_not_search_the_text_it_filled_in() {
    let mut server = Server::new(&[]);
    server.call(
        "graph_create",
        json!({"spec": {"name": "format", "entry": "format", "output_key": "text",
            "nodes": [{"id": "format", "type": "state_transform", "config": {"operations": [
                {"op": "format", "path": "text", "values": ["a", "b"],
                 "template": "{a}, {b} and {c} {"}]}}],
            "edges": [{"from": "format", "to": "END"}]}}),
    );

    let run = server.call(
        "graph_execute",
        json!({"graph_id": "format", "input": {"a": "{b}", "b": "{a}"}}),
    );

    assert_eq!(run["data"]["final_state"], "{b}, {a} and {c} {");
}

#[test]
fn parallel_steps_add_to_what_is_there_once() {
    let mut server = Server::new(&[]);
    let step = |id: &str, n: u32| {
        json!({"id": id, "type": "state_transform", "config": {"operations": [
            {"op": "append", "path": "results", "value": id},
            {"op": "increment", "path": "count", "value": n},
            {"op": "merge", "path": "facts", "value": {id: n}}]}})
    };
    let created = server.call(
        "graph_create",
        json!({"spec": {"name": "parallel", "entry": "fork",
            "reducers": {"results": "append", "count": "add", "facts": "merge"},
            "nodes": [{"id": "fork", "type": "passthrough"}, step("left", 1), step("right", 2)],
            "edges": [{"from": "fork", "to": "left"}, {"from": "fork", "to": "right"},
                      {"from": "left", "to": "END"}, {"from": "right", "to": "END"}]}}),
    );
    assert_eq!(created["ok"], true, "{created}");

    let run = server.call(
        "graph_execute",
        json!({"graph_id": "parallel",
               "input": {"results": ["old"], "count": 10, "facts": {"left": 0}}}),
    );

    let state = &run["data"]["state"];
    assert_eq!(state["results"], json!(["old", "left", "right"]));
    assert_eq!(state["count"], json!(13.0));
    assert_eq!(state["facts"], json!({"left": 1, "right": 2}));
}

#[test]
fn a_loop_completes_with_a_checkpoint_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("checkpoints.db");
    let mut server = Server::new(&["--checkpoint-db-path", path.to_str().unwrap()]);
    let created = server.call(
        "graph_create",
        json!({"spec": {"name": "loop", "entry": "inc", "nodes": [
            {"id": "inc", "type": "state_transform", "config": {"operations": [
                {"op": "increment", "path": "count", "value": 1}]}},
            {"id": "again", "type": "router", "config": {"rules": [
                {"path": "count", "op": "lt", "value": 3, "targets": ["inc"]}], "default": ["END"]}}],
            "edges": [{"from": "inc", "to": "again"}]}}),
    );
    assert_eq!(created["ok"], true, "{created}");

    let run = server.call("graph_execute", json!({"graph_id": "loop", "input": {}}));

    assert_eq!(run["data"]["success"], true, "{run}");
    assert_eq!(run["data"]["state"]["count"], json!(3.0));
}
