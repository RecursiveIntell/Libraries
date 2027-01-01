//! Calls over a real HTTP connection to a small provider inside the test.

use llm_pipeline::{
    backend::{BackoffConfig, MockBackend},
    events::{Event, FnEventHandler},
    payload::Payload,
    ExecCtx, LlmCall, PipelineError, PipelineLimits, RetryConfig,
};
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{
    atomic::{AtomicU32, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

/// What the provider does with one request.
#[derive(Clone)]
struct Answer {
    status: u16,
    /// Sent one by one, so that the client reads them separately.
    chunks: Vec<Vec<u8>>,
    delay: Duration,
}

impl Answer {
    fn json(value: Value) -> Self {
        Self::stream([value.to_string()])
    }

    fn stream<T: Into<Vec<u8>>>(chunks: impl IntoIterator<Item = T>) -> Self {
        Self {
            status: 200,
            chunks: chunks.into_iter().map(Into::into).collect(),
            delay: Duration::ZERO,
        }
    }

    fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    fn send(&self, mut client: &TcpStream) -> std::io::Result<()> {
        client.set_nodelay(true)?;
        std::thread::sleep(self.delay);
        write!(
            client,
            "HTTP/1.1 {} X\r\nretry-after: 7\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            self.status
        )?;
        for chunk in &self.chunks {
            write!(client, "{:x}\r\n", chunk.len())?;
            client.write_all(chunk)?;
            client.write_all(b"\r\n")?;
            client.flush()?;
            std::thread::sleep(Duration::from_millis(20));
        }
        client.write_all(b"0\r\n\r\n")
    }
}

/// Gives each request the next answer, and the last answer from then on.
struct Provider {
    url: String,
    requests: Arc<Mutex<Vec<Value>>>,
}

impl Provider {
    fn start(answers: impl IntoIterator<Item = Answer>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let seen = requests.clone();
        let answers: Vec<Answer> = answers.into_iter().collect();
        std::thread::spawn(move || {
            for client in listener.incoming() {
                let client = client.unwrap();
                let number = {
                    let mut seen = seen.lock().unwrap();
                    seen.push(read_body(&client));
                    seen.len()
                };
                // The client may have hung up, which is its own business.
                let _ = answers[number.min(answers.len()) - 1].send(&client);
            }
        });
        Self { url, requests }
    }

    fn requests(&self) -> Vec<Value> {
        self.requests.lock().unwrap().clone()
    }
}

fn read_body(client: &TcpStream) -> Value {
    let mut reader = BufReader::new(client);
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let line = line.trim().to_ascii_lowercase();
        if line.is_empty() {
            break;
        }
        if let Some(value) = line.strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    serde_json::from_slice(&body).unwrap()
}

/// A complete Ollama answer that cost `tokens` tokens.
fn ollama(text: &str, tokens: u32) -> Answer {
    Answer::json(json!({"response": text, "done": true, "eval_count": tokens}))
}

fn call() -> LlmCall {
    LlmCall::new("test", "{input}")
}

fn limits(change: impl FnOnce(&mut PipelineLimits)) -> PipelineLimits {
    let mut limits = PipelineLimits::default();
    change(&mut limits);
    limits
}

// -- Budgets, limits and retries --

#[test]
fn parallel_calls_that_share_a_budget_all_finish() {
    const THREADS: u32 = 8;
    const CALLS: u32 = 10_000;
    let ctx = Arc::new(
        ExecCtx::builder("http://unused.invalid")
            .backend(Arc::new(MockBackend::with_usage("ok", 1)))
            .with_token_budget(THREADS * CALLS + 7)
            .build(),
    );
    let (done, finished) = std::sync::mpsc::channel();
    for _ in 0..THREADS {
        let (ctx, done) = (ctx.clone(), done.clone());
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            runtime.block_on(async {
                for _ in 0..CALLS {
                    call().invoke(&ctx, json!("hi")).await.unwrap();
                }
            });
            done.send(()).unwrap();
        });
    }
    for _ in 0..THREADS {
        assert!(
            finished.recv_timeout(Duration::from_secs(60)).is_ok(),
            "a call never returns"
        );
    }
    let left = ctx.token_budget.as_ref().unwrap().load(Ordering::SeqCst);
    assert_eq!(left, 7);
}

#[tokio::test]
async fn nothing_is_sent_once_the_budget_is_used_up() {
    for (budget, first_call_fits) in [(10, true), (4, false)] {
        let provider = Provider::start([ollama("ok", 10)]);
        let ctx = ExecCtx::builder(&provider.url)
            .with_token_budget(budget)
            .build();
        let first = call().invoke(&ctx, json!("hi")).await;
        assert_eq!(first.is_ok(), first_call_fits);
        for _ in 0..3 {
            let next = call().invoke(&ctx, json!("hi")).await;
            assert!(matches!(next, Err(PipelineError::BudgetExceeded { .. })));
        }
        assert_eq!(provider.requests().len(), 1);
    }
}

#[tokio::test]
async fn a_bad_answer_is_not_retried_once_the_budget_is_used_up() {
    for retry in [
        RetryConfig::new(3),
        RetryConfig::new(3).best_of_n(3, vec![]),
    ] {
        let provider = Provider::start([ollama("no json here", 10)]);
        let ctx = ExecCtx::builder(&provider.url)
            .with_token_budget(10)
            .build();
        let answer = call()
            .expecting_json()
            .with_retry(retry)
            .invoke(&ctx, json!("hi"))
            .await;
        assert!(matches!(answer, Err(PipelineError::BudgetExceeded { .. })));
        assert_eq!(provider.requests().len(), 1);
    }
}

#[tokio::test]
async fn the_token_limit_per_call_reaches_ollama() {
    let provider = Provider::start([ollama("ok", 1)]);
    let ctx = ExecCtx::builder(&provider.url)
        .with_limits(limits(|l| l.max_tokens_per_call = Some(50)))
        .build();
    call().invoke(&ctx, json!("hi")).await.unwrap();
    call()
        .with_system("Be brief.")
        .with_streaming(true)
        .invoke(&ctx, json!("hi"))
        .await
        .unwrap();
    for request in provider.requests() {
        assert_eq!(request["options"]["num_predict"], 50);
    }
}

#[cfg(feature = "openai")]
#[tokio::test]
async fn the_token_limit_per_call_reaches_openai() {
    let provider = Provider::start([
        Answer::json(json!({"choices": [{"message": {"content": "ok"}}]})),
        Answer::stream(["data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n"]),
    ]);
    let ctx = ExecCtx::builder(&provider.url)
        .openai()
        .with_limits(limits(|l| l.max_tokens_per_call = Some(50)))
        .build();
    for streaming in [false, true] {
        let call = call().with_streaming(streaming);
        call.invoke(&ctx, json!("hi")).await.unwrap();
    }
    for request in provider.requests() {
        assert_eq!(request["max_tokens"], 50);
    }
}

#[cfg(feature = "anthropic")]
#[tokio::test]
async fn the_token_limit_per_call_reaches_anthropic() {
    let provider = Provider::start([
        Answer::json(json!({"content": [{"type": "text", "text": "ok"}]})),
        Answer::stream(["data: {\"type\":\"message_stop\"}\n\n"]),
    ]);
    let ctx = ExecCtx::builder(&provider.url)
        .anthropic_with_key("test-key")
        .with_limits(limits(|l| l.max_tokens_per_call = Some(50)))
        .build();
    for streaming in [false, true] {
        let call = call().with_streaming(streaming);
        call.invoke(&ctx, json!("hi")).await.unwrap();
    }
    for request in provider.requests() {
        assert_eq!(request["max_tokens"], 50);
    }
}

#[tokio::test]
async fn a_call_gets_the_longer_time_it_asked_for() {
    let slow = ollama("ok", 1).after(Duration::from_millis(600));
    let provider = Provider::start([slow]);
    let ctx = ExecCtx::builder(&provider.url)
        .with_limits(limits(|l| l.request_timeout = Duration::from_millis(200)))
        .build();
    let patient = call().with_timeout(Duration::from_secs(30));
    assert!(patient.invoke(&ctx, json!("hi")).await.is_ok());
    assert!(call().invoke(&ctx, json!("hi")).await.is_err());
}

#[tokio::test]
async fn a_provider_that_is_restarting_is_tried_again() {
    let closed_port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    for streaming in [false, true] {
        let retries = Arc::new(AtomicU32::new(0));
        let seen = retries.clone();
        let builder = ExecCtx::builder(format!("http://{closed_port}"))
            .backoff(BackoffConfig {
                max_retries: 2,
                initial_delay: Duration::from_millis(1),
                ..BackoffConfig::standard()
            })
            .event_handler(Arc::new(FnEventHandler(move |event: Event| {
                if matches!(event, Event::TransportRetry { .. }) {
                    seen.fetch_add(1, Ordering::SeqCst);
                }
            })));
        #[cfg(feature = "openai")]
        let builder = if streaming { builder.openai() } else { builder };
        let answer = call()
            .with_streaming(streaming)
            .invoke(&builder.build(), json!("hi"))
            .await;
        assert!(matches!(answer, Err(PipelineError::Request(_))));
        assert_eq!(retries.load(Ordering::SeqCst), 2);
    }
}
