use barnacle_cli::Cli;
use clap::Parser as _;

// `Cli::parse` prints help and version to stdout and exits 0, and exits 2 on
// a usage error, so only command failures reach `Result`.
fn main() -> anyhow::Result<()> {
    barnacle_cli::run(Cli::parse())
}
