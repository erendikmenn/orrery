mod runner;
mod wire;

use anyhow::Result;
use clap::Parser;

#[tokio::main]
async fn main() -> Result<()> {
    let options = runner::Options::parse();
    let summary = runner::run(options).await?;
    println!("{}", serde_json::to_string_pretty(&summary)?);
    Ok(())
}
