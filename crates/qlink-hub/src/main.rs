use anyhow::Result;
use clap::Parser;
use qlink_hub::{start_hub, HubArgs};

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "qlink_hub=info,qlink_net=info".into()),
        )
        .init();

    let args = HubArgs::parse();
    let (_bound, handle) = start_hub(args).await?;
    handle.await??;
    Ok(())
}
