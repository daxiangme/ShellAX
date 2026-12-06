use std::io::Write as _;

use shellax_ext_winops::protocol::MANIFEST_JSON;
use shellax_ext_winops::{init_crypto_provider, rpc};
use tokio::io::BufReader;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--manifest") {
        let mut out = std::io::stdout().lock();
        let _ = writeln!(out, "{MANIFEST_JSON}");
        let _ = out.flush();
        return;
    }
    if args.iter().any(|a| a == "--version" || a == "-V") {
        println!("shellax-ext-winops {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    init_crypto_provider();
    init_logging();

    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("failed to initialize tokio runtime: {e}");
            std::process::exit(1);
        }
    };

    if let Err(e) = rt.block_on(async {
        let stdin = BufReader::new(tokio::io::stdin());
        let stdout = tokio::io::stdout();
        rpc::serve_ndjson(stdin, stdout).await
    }) {
        tracing::error!("sidecar terminated with error: {e:#}");
        std::process::exit(1);
    }
}

fn init_logging() {
    use tracing_subscriber::EnvFilter;

    // Stdout is strictly reserved for NDJSON RPC messages; all logs MUST go to stderr.
    let filter = EnvFilter::try_from_env("SHELLAX_WINOPS_LOG")
        .unwrap_or_else(|_| EnvFilter::new("warn"));

    let _ = tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_ansi(false)
        .with_target(false)
        .with_env_filter(filter)
        .try_init();
}
