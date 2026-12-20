//! Live native-tool probe against a real Ollama service. Evidence tool for G2.
//! Usage: g2_live_probe <base_url> <model>
use aidens_provider_kit::OllamaProvider;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let base_url = args
        .next()
        .unwrap_or_else(|| "http://127.0.0.1:11434".into());
    let model = args.next().unwrap_or_else(|| "qwen3.5:2b".into());
    let provider = OllamaProvider::new(base_url, model)?;
    let receipt = provider.probe_native_tool_calling().await?;
    println!("{}", serde_json::to_string_pretty(&receipt)?);
    Ok(())
}
