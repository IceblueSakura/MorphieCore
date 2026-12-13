//! Minimal loopback bootstrap; startup never prints credential values.
use clap::Parser;
use morphiecore::credential::default_config_directory;
use morphiecore::gateway::startup::bootstrap::Bootstrap;
#[path = "support/shutdown.rs"]
mod shutdown;
#[derive(Parser)]
struct Options {
    /// Validate through production construction without listening or starting maintenance.
    #[arg(long, group = "inspection")]
    validate: bool,
    /// Show the compiled model/binding catalog without opening configuration or credentials.
    #[arg(long, group = "inspection", conflicts_with_all = ["config", "credentials_dir", "proxy"])]
    catalog: bool,
    /// Validate and explain effective settings and account-bound candidates, without serving.
    #[arg(long, group = "inspection")]
    explain: bool,
    /// Emit one JSON document for --validate, --explain or --catalog.
    #[arg(long, requires = "inspection")]
    json: bool,
    /// Override the default ~/.local/share/morphiecore/credentials directory.
    #[arg(long)]
    credentials_dir: Option<std::path::PathBuf>,
    /// Override the default ~/.local/share/morphiecore/gateway.json file.
    #[arg(long)]
    config: Option<std::path::PathBuf>,
    /// Override gateway.json and environment proxies.
    #[arg(long)]
    proxy: Option<String>,
}
#[tokio::main]
async fn main() -> std::process::ExitCode {
    let options = match Options::try_parse() {
        Ok(options) => options,
        Err(error) => {
            if matches!(
                error.kind(),
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion
            ) {
                let _ = error.print();
                return std::process::ExitCode::SUCCESS;
            }
            eprintln!("Invalid startup arguments; use --help. Values are not echoed.");
            return std::process::ExitCode::FAILURE;
        }
    };
    if options.catalog {
        return report(
            morphiecore::gateway::startup::inspection::catalog(),
            options.json,
        );
    }
    let proxy = options.proxy.as_deref();
    let directory = options.credentials_dir.as_deref();
    let json = options.json;
    let config = match options.config {
        Some(path) => path,
        None => match default_config_directory() {
            Ok(root) => root.join("gateway.json"),
            Err(error) => {
                if json {
                    println!(
                        "{}",
                        serde_json::json!({"error":{"message":error.to_string()}})
                    );
                } else {
                    eprintln!("MorphieCore startup failed: {error}");
                }
                return std::process::ExitCode::FAILURE;
            }
        },
    };
    if options.explain {
        return report(Bootstrap::explain(&config, directory, proxy), json);
    }
    if options.validate {
        return match Bootstrap::validate(&config, directory, proxy) {
            Ok(()) => {
                if json {
                    println!("{}", serde_json::json!({"valid":true}));
                } else {
                    println!("Gateway configuration and local bindings are valid.");
                }
                std::process::ExitCode::SUCCESS
            }
            Err(error) => report(Err(error), json),
        };
    }
    let bootstrap = match Bootstrap::from_options(&config, directory, proxy) {
        Ok(value) => value,
        Err(error) => {
            eprintln!("MorphieCore startup failed: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let owner = bootstrap.gateway.clone();
    let result = serve(bootstrap).await;
    owner.shutdown_diagnostics().await;
    result
}
async fn serve(bootstrap: Bootstrap) -> std::process::ExitCode {
    let shutdown = match shutdown::signal() {
        Ok(signal) => signal,
        Err(error) => {
            eprintln!("Shutdown signal setup failed: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    let listener = match tokio::net::TcpListener::bind(bootstrap.listen).await {
        Ok(value) => value,
        Err(error) => {
            eprintln!("Loopback listener failed: {error}");
            return std::process::ExitCode::FAILURE;
        }
    };
    if let Ok(address) = listener.local_addr() {
        println!("MorphieCore listening on http://{address}");
    }
    let result = bootstrap.gateway.serve(listener, shutdown).await;
    match result {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(_) => {
            eprintln!("MorphieCore server stopped with an I/O error");
            std::process::ExitCode::FAILURE
        }
    }
}

fn report(
    result: Result<serde_json::Value, morphiecore::gateway::StartupError>,
    json: bool,
) -> std::process::ExitCode {
    match result {
        Ok(value) => {
            if json {
                println!("{value}");
            } else {
                if let Some(semantics) = value["semantics"].as_str() {
                    println!("{semantics}");
                }
                for section in [
                    "routing",
                    "oauth",
                    "delivery",
                    "resources",
                    "providers",
                    "proxy_source",
                    "files_enabled",
                    "diagnostics_enabled",
                    "diagnostics",
                ] {
                    if let Some(settings) = value.get(section) {
                        println!(
                            "{section}: {}",
                            serde_json::to_string_pretty(settings).expect("JSON value")
                        );
                    }
                }
                if let Some(rows) = value
                    .get("models")
                    .or_else(|| value.get("selections"))
                    .and_then(|v| v.as_array())
                {
                    for row in rows {
                        println!("{}", serde_json::to_string_pretty(row).expect("JSON value"));
                    }
                }
            }
            std::process::ExitCode::SUCCESS
        }
        Err(error) => {
            if json {
                println!("{}", serde_json::json!({"error":error.diagnostic()}));
            } else {
                eprintln!("Configuration inspection failed: {error}");
            }
            std::process::ExitCode::FAILURE
        }
    }
}
