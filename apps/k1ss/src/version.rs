/// The version `k1ss --version` prints as `k1ss <version>`, on one line.
///
/// Earlier releases run `<new binary> --version` and read that line, the
/// controller before `sudo k1ss update` installs a release and the Agent
/// before it installs the binary the controller sent: it must keep that
/// format, or no earlier release can update to this one.
pub(crate) const VERSION: &str = match option_env!("K1SS_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// The version in what `k1ss --version` printed, as [`VERSION`] describes.
pub(crate) fn reported(output: &str) -> Option<&str> {
    output.strip_prefix("k1ss ").map(str::trim_end)
}

pub(crate) fn architecture() -> &'static str {
    std::env::consts::ARCH
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory, Parser};

    use super::*;
    use crate::cli::{AgentCommand, Cli, Commands};

    #[test]
    fn version_defaults_to_the_package_version() {
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn version_flag_prints_the_build_version() {
        let printed = Cli::command().render_version();
        assert_eq!(printed, format!("k1ss {VERSION}\n"));
        assert_eq!(reported(&printed), Some(VERSION));
        assert_eq!(reported("k1ss-lab 1.2.3\n"), None);
    }

    /// Earlier releases run these commands of a newer binary: they must keep
    /// parsing with the same name, flags and meaning.
    #[test]
    fn commands_run_by_earlier_releases_keep_parsing() {
        let install =
            Cli::try_parse_from(["k1ss", "agent", "install", "--unit", "k1ss-agent.service"]);
        assert!(
            matches!(
                &install,
                Ok(Cli {
                    command: Commands::Agent {
                        command: AgentCommand::Install { unit }
                    }
                }) if unit == "k1ss-agent.service"
            ),
            "{install:?}"
        );
        let restart = Cli::try_parse_from(["k1ss", "restart"]);
        assert!(
            matches!(
                restart,
                Ok(Cli {
                    command: Commands::Restart
                })
            ),
            "{restart:?}"
        );
    }

    #[test]
    fn architecture_matches_the_release_archive_names() {
        assert!(["x86_64", "aarch64"].contains(&architecture()));
    }
}
