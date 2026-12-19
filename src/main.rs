use clap::Parser;
use remarkable_studio::cli::{Cli, run_cli};

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    match run_cli(cli).await {
        Ok(out) => {
            if !out.is_empty() {
                println!("{out}");
            }
        }
        Err(err) => {
            eprintln!("error: {err}");
            std::process::exit(1);
        }
    }
}
