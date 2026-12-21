mod cli;
#[cfg(feature = "gui")]
mod gui;

use anyhow::Result;
use clap::Parser;

fn main() -> Result<()> {
    cli::run(cli::Cli::parse())
}
