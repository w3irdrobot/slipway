//! Command-line argument parsing.

use clap::Parser;

/// A Linux tray and desktop app for a Tailscale tailnet.
#[derive(Debug, Parser)]
#[command(name = "slipway", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
    /// Start with the main window hidden; only the tray icon runs.
    #[arg(long)]
    pub minimized: bool,
}

#[derive(Debug, clap::Subcommand)]
pub enum Command {
    /// Switch exit nodes once using the configured group and strategy.
    Rotate,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Result<Cli, clap::Error> {
        let argv = std::iter::once("slipway").chain(args.iter().copied());
        Cli::try_parse_from(argv)
    }

    #[test]
    fn with_no_flags_the_window_opens() {
        assert!(!parse(&[]).unwrap().minimized);
    }

    #[test]
    fn minimized_starts_hidden() {
        assert!(parse(&["--minimized"]).unwrap().minimized);
    }

    #[test]
    fn unknown_flags_are_rejected() {
        assert!(parse(&["--minimize"]).is_err());
        assert!(parse(&["--minimized", "--nope"]).is_err());
    }
}
