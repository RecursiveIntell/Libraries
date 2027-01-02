//! Calls over a real HTTP connection to a small provider inside the test.

use llm_pipeline::{
    backend::{BackoffConfig, MockBackend},
    events::{Event, FnEventHandler},
    payload::Payload,
    ExecCtx, LlmCall, LlmConfig, Pipeline, PipelineError, PipelineInput, PipelineLimits,
    RetryConfig, Stage, ToolLoopRequest, ToolLoopRunner,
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

    /// Closes the connection without an answer.
    fn hang_up() -> Self {
        Self::stream::<String>([]).with_status(0)
    }

    fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }

    fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }

    /// Sends each chunk in a packet of its own, with the headers in the first
    /// and the end of the response in the last.
    fn send(&self, mut client: &TcpStream) -> std::io::Result<()> {
        if self.status == 0 {
            return Ok(());
        }
        client.set_nodelay(true)?;
        std::thread::sleep(self.delay);
        let mut packet = format!(
            "HTTP/1.1 {} X\r\nretry-after: 7\r\ntransfer-encoding: chunked\r\nconnection: close\r\n\r\n",
            self.status
        )
        .into_bytes();
        let chunks: Vec<_> = self.chunks.iter().filter(|c| !c.is_empty()).collect();
        for (number, chunk) in chunks.iter().enumerate() {
            if number > 0 {
                client.write_all(&std::mem::take(&mut packet))?;
                std::thread::sleep(Duration::from_millis(20));
            }
            write!(packet, "{:x}\r\n", chunk.len())?;
            packet.extend_from_slice(chunk);
            packet.extend_from_slice(b"\r\n");
        }
        packet.extend_from_slice(b"0\r\n\r\n");
        client.write_all(&packet)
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

/// JSON lines as Ollama streams them.
fn lines(frames: &[Value]) -> String {
    frames.iter().map(|frame| format!("{frame}\n")).collect()
}

/// JSON frames as OpenAI and Anthropic stream them.
#[cfg(any(feature = "openai", feature = "anthropic"))]
fn events(frames: &[Value]) -> String {
    let event = |frame| format!("data: {frame}\n\n");
    frames.iter().map(event).collect()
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

#[tokio::test]
async fn a_tool_loop_survives_a_lost_connection() {
    let provider = Provider::start([
        Answer::hang_up(),
        Answer::json(json!({"message": {"content": "ok"}})),
    ]);
    let ctx = ExecCtx::builder(&provider.url)
        .backoff(BackoffConfig {
            max_retries: 1,
            initial_delay: Duration::from_millis(1),
            ..BackoffConfig::standard()
        })
        .build();
    let answer = ToolLoopRunner::from_registry(llm_tool_runtime::ToolRegistry::new())
        .run_ollama(&ctx, ToolLoopRequest::new("m", "hi"))
        .await;
    assert_eq!(answer.unwrap().final_text, "ok");
    assert_eq!(provider.requests().len(), 2);
}

// -- Answers that fail on the way --

#[cfg(feature = "anthropic")]
#[tokio::test]
async fn an_anthropic_error_status_is_an_error() {
    let busy =
        json!({"type": "error", "error": {"type": "overloaded_error", "message": "Overloaded"}});
    for streaming in [false, true] {
        let provider = Provider::start([
            Answer::json(busy.clone()).with_status(429),
            Answer::json(busy.clone()).with_status(529),
        ]);
        let builder = || ExecCtx::builder(&provider.url).anthropic_with_key("test-key");
        let call = call().with_streaming(streaming);
        match call.invoke(&builder().build(), json!("hi")).await {
            Err(PipelineError::HttpError {
                status: 429,
                body,
                retry_after,
            }) => {
                assert!(body.contains("Overloaded"));
                assert_eq!(retry_after, Some(Duration::from_secs(7)));
            }
            other => panic!("not a rate limit: {other:?}"),
        }

        let backoff = BackoffConfig {
            max_retries: 2,
            initial_delay: Duration::from_millis(1),
            respect_retry_after: false,
            ..BackoffConfig::standard()
        };
        let ctx = builder().backoff(backoff).build();
        assert!(call.invoke(&ctx, json!("hi")).await.is_err());
        assert_eq!(provider.requests().len(), 1 + 3, "529 is worth a retry");
    }
}

/// Streams `start`, then an error frame or nothing, and expects an error.
async fn a_broken_stream_is_an_error(
    start: String,
    error: String,
    build: impl Fn(&str) -> ExecCtx,
    call: LlmCall,
) {
    for (rest, expected) in [
        (error, "out of memory"),
        (String::new(), "ended before the answer was complete"),
    ] {
        let provider = Provider::start([Answer::stream([start.clone(), rest])]);
        let answer = call
            .clone()
            .with_streaming(true)
            .invoke(&build(&provider.url), json!("hi"))
            .await;
        let error = answer.map(|answer| answer.raw_response).unwrap_err();
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[tokio::test]
async fn a_broken_ollama_stream_is_an_error() {
    let build = |url: &str| ExecCtx::builder(url).build();
    let error = lines(&[json!({"error": "out of memory"})]);
    let generate = lines(&[json!({"response": "The ans", "done": false})]);
    a_broken_stream_is_an_error(generate.clone(), error.clone(), build, call()).await;
    let chat = lines(&[json!({"message": {"content": "The ans"}, "done": false})]);
    let chat_call = call().with_system("Be brief.");
    a_broken_stream_is_an_error(chat.clone(), error.clone(), build, chat_call).await;

    for rest in [error, String::new()] {
        let provider = Provider::start([Answer::stream([chat.clone(), rest.clone()])]);
        let mut request = ToolLoopRequest::new("m", "hi");
        request.stream = true;
        let answer = ToolLoopRunner::from_registry(llm_tool_runtime::ToolRegistry::new())
            .run_ollama(&build(&provider.url), request)
            .await;
        assert!(answer.is_err(), "{:?}", answer.map(|a| a.final_text));

        let provider = Provider::start([Answer::stream([generate.clone(), rest])]);
        #[allow(deprecated)]
        let answer = llm_pipeline::client::call_llm_streaming::<Value, _>(
            &reqwest::Client::new(),
            &provider.url,
            "m",
            "hi",
            &LlmConfig::default(),
            |_| {},
        )
        .await;
        assert!(answer.is_err(), "{:?}", answer.map(|a| a.raw_response));
    }
}

#[cfg(feature = "openai")]
#[tokio::test]
async fn a_broken_openai_stream_is_an_error() {
    let build = |url: &str| ExecCtx::builder(url).openai().build();
    // Some servers send `"error": null` with every frame.
    let start = events(&[
        json!({"choices": [{"delta": {"content": "The ans"}, "finish_reason": null}], "error": null}),
    ]);
    let error = events(&[json!({"error": {"message": "out of memory", "code": 500}})]);
    a_broken_stream_is_an_error(start, error, build, call()).await;
}

#[cfg(feature = "anthropic")]
#[tokio::test]
async fn a_broken_anthropic_stream_is_an_error() {
    let build = |url: &str| ExecCtx::builder(url).anthropic_with_key("k").build();
    let start = events(&[
        json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "The ans"}}),
    ]);
    let error = events(&[
        json!({"type": "error", "error": {"type": "api_error", "message": "out of memory"}}),
    ]);
    a_broken_stream_is_an_error(start, error, build, call()).await;
}

// -- Streamed answers arrive whole --

/// Cuts the stream in the middle of its first non-ASCII character.
fn split_in_a_character(stream: String) -> Answer {
    let bytes = stream.into_bytes();
    let cut = bytes.iter().position(|byte| !byte.is_ascii()).unwrap() + 1;
    Answer::stream([bytes[..cut].to_vec(), bytes[cut..].to_vec()])
}

#[tokio::test]
async fn a_character_split_between_two_chunks_survives() {
    let provider = Provider::start([split_in_a_character(lines(&[
        json!({"response": "El niño", "done": false}),
        json!({"response": "", "done": true}),
    ]))]);
    let ctx = ExecCtx::builder(&provider.url).build();
    let call = call().with_streaming(true);
    let answer = call.invoke(&ctx, json!("hi")).await.unwrap();
    assert_eq!(answer.raw_response, "El niño");

    #[cfg(feature = "openai")]
    {
        let provider = Provider::start([split_in_a_character(events(&[
            json!({"choices": [{"delta": {"content": "日本語"}, "finish_reason": "stop"}]}),
        ]))]);
        let ctx = ExecCtx::builder(&provider.url).openai().build();
        let answer = call.invoke(&ctx, json!("hi")).await.unwrap();
        assert_eq!(answer.raw_response, "日本語");
    }
}

#[tokio::test]
async fn a_streaming_pipeline_delivers_every_token() {
    let words: Vec<String> = (0..20).map(|n| format!("w{n} ")).collect();
    let mut frames: Vec<Value> = words
        .iter()
        .map(|word| json!({"response": word, "done": false}))
        .collect();
    frames.push(json!({"response": "", "done": true}));
    // The whole answer in one piece, the end included.
    let provider = Provider::start([Answer::stream([lines(&frames)])]);

    let pipeline = Pipeline::<Value>::builder()
        .add_stage(Stage::new("stage", "{input}"))
        .build()
        .unwrap();
    for _ in 0..10 {
        let mut tokens = String::new();
        let client = reqwest::Client::new();
        let result = pipeline
            .execute_streaming(
                &client,
                &provider.url,
                PipelineInput::new("hi"),
                |_| {},
                |_, token| tokens.push_str(token),
            )
            .await
            .unwrap();
        assert_eq!(tokens, words.concat());
        assert_eq!(result.stage_results[0].raw_response, tokens);
    }
}

// -- Streamed answers are charged too --

#[cfg(feature = "openai")]
#[tokio::test]
async fn a_streamed_openai_answer_is_charged_to_the_budget() {
    let answer = Answer::stream([
        events(&[
            json!({"choices": [{"delta": {"content": "ok"}, "finish_reason": "stop"}], "usage": null}),
            json!({"choices": [], "usage": {"prompt_tokens": 8, "completion_tokens": 2}}),
        ]),
        "data: [DONE]\n\n".to_string(),
    ]);
    let strict = Answer::json(json!({"detail": "extra field not permitted: stream_options"}));
    for answers in [vec![answer.clone()], vec![strict.with_status(422), answer]] {
        let requests = answers.len();
        let provider = Provider::start(answers);
        let ctx = ExecCtx::builder(&provider.url)
            .openai()
            .with_token_budget(100)
            .build();
        let call = call().with_streaming(true);
        let output = call.invoke(&ctx, json!("hi")).await.unwrap();
        assert_eq!(output.raw_response, "ok");
        assert_eq!(ctx.token_budget.unwrap().load(Ordering::SeqCst), 90);

        let seen = provider.requests();
        assert_eq!(seen.len(), requests);
        assert_eq!(seen[0]["stream_options"]["include_usage"], true);
        if requests == 2 {
            assert!(seen[1].get("stream_options").is_none());
        }
    }
}

#[cfg(feature = "anthropic")]
#[tokio::test]
async fn a_streamed_anthropic_answer_is_charged_to_the_budget() {
    let provider = Provider::start([Answer::stream([events(&[
        json!({"type": "message_start", "message": {"usage": {"input_tokens": 8, "output_tokens": 1}}}),
        json!({"type": "content_block_delta", "delta": {"type": "text_delta", "text": "ok"}}),
        json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 2}}),
        json!({"type": "message_stop"}),
    ])])]);
    let ctx = ExecCtx::builder(&provider.url)
        .anthropic_with_key("k")
        .with_token_budget(100)
        .build();
    let call = call().with_streaming(true);
    call.invoke(&ctx, json!("hi")).await.unwrap();
    assert_eq!(ctx.token_budget.unwrap().load(Ordering::SeqCst), 90);
}
