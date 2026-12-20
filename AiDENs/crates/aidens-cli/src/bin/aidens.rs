//! `aidens`: short name for the `aidens-cli` entry point.

fn main() -> anyhow::Result<()> {
    aidens_cli::cli_main()
}
