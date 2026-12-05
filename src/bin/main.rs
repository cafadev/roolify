use loco_rs::cli;
use migration::Migrator;
use roolify::app::App;

#[tokio::main]
async fn main() -> loco_rs::Result<()> {
    // `login`, `apps`, `deploy` and `logs` talk to a remote panel; every
    // other command is the Loco CLI (`start`, `task`, `db`, ...).
    if let Some(code) = roolify::client::main().await {
        std::process::exit(code);
    }
    cli::main::<App, Migrator>().await
}
