use std::net::SocketAddr;

use anyhow::{Context, bail};
use clap::Parser;
use orrery_faultproxy::{Fault, Stats, control_router_with_stats, serve_with_stats};
use tokio::{net::TcpListener, sync::watch};

#[derive(Parser)]
#[command(about = "Local TCP fault injector with HTTP control at /fault")]
struct Args {
    #[arg(long, default_value = "127.0.0.1:29001")]
    listen: SocketAddr,
    #[arg(long)]
    upstream: SocketAddr,
    #[arg(long, default_value = "127.0.0.1:29002")]
    control: SocketAddr,
    #[arg(long, default_value_t = 1024)]
    max_connections: usize,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if !args.control.ip().is_loopback() {
        bail!("control address must be loopback (the control API has no authentication)");
    }
    if args.max_connections == 0 {
        bail!("max-connections must be positive");
    }
    let listener = TcpListener::bind(args.listen).await.context("bind proxy")?;
    let control = TcpListener::bind(args.control)
        .await
        .context("bind control API")?;
    let (faults, receiver) = watch::channel(Fault::default());
    let (shutdown, stopped) = watch::channel(false);
    let stats = std::sync::Arc::new(Stats::default());
    let mut proxy = tokio::spawn(serve_with_stats(
        listener,
        args.upstream,
        receiver,
        stopped,
        args.max_connections,
        std::sync::Arc::clone(&stats),
    ));
    let control_shutdown = shutdown.subscribe();
    let mut api = tokio::spawn(async move {
        axum::serve(control, control_router_with_stats(faults, stats))
            .with_graceful_shutdown(async move {
                let mut receiver = control_shutdown;
                let _ = receiver.wait_for(|stopped| *stopped).await;
            })
            .await
    });
    eprintln!(
        "proxy={} upstream={} control={}",
        args.listen, args.upstream, args.control
    );
    let result = tokio::select! {
        result = &mut proxy => result.context("proxy task")?.context("proxy listener"),
        result = &mut api => result.context("control task")?.context("control server"),
        result = tokio::signal::ctrl_c() => result.context("listen for shutdown"),
    };
    shutdown.send_replace(true);
    // A control client may hold an HTTP request open indefinitely. Bound shutdown.
    if !proxy.is_finished() {
        proxy.await.context("proxy shutdown")??;
    }
    if !api.is_finished()
        && tokio::time::timeout(std::time::Duration::from_secs(2), &mut api)
            .await
            .is_err()
    {
        api.abort();
        let _ = api.await;
    }
    result
}
