pub(crate) const VERSION: &str = match option_env!("K1SS_BUILD_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "used by the update flow, not wired yet")
)]
pub(crate) fn architecture() -> &'static str {
    std::env::consts::ARCH
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;
    use crate::cli::Cli;

    #[test]
    fn version_defaults_to_the_package_version() {
        assert_eq!(VERSION, env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn version_flag_prints_the_build_version() {
        assert_eq!(Cli::command().render_version(), format!("k1ss {VERSION}\n"));
    }

    #[test]
    fn architecture_matches_the_release_archive_names() {
        assert!(["x86_64", "aarch64"].contains(&architecture()));
    }
}
