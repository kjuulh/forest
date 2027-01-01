mod global_flag_tests {
    use super::super::*;

    #[test]
    fn forest_server_is_accepted_after_the_subcommand() {
        let cmd = Command::try_parse_from([
            "forest",
            "publish",
            "--dry-run",
            "--forest-server",
            "https://api.example",
        ])
        .unwrap();
        assert_eq!(
            cmd.config.forest_server.as_deref(),
            Some("https://api.example")
        );
    }

    #[test]
    fn context_is_accepted_after_the_subcommand() {
        let cmd = Command::try_parse_from(["forest", "publish", "--context", "work"]).unwrap();
        assert_eq!(cmd.config.context.as_deref(), Some("work"));
    }
}

mod release_parser_tests {
    use super::super::*;

    #[test]
    fn release_rejects_ref_instead_of_ignoring_it() {
        for subcommand in [None, Some("release")] {
            for slug in [None, Some("prepared-slug")] {
                for option in ["--ref", "-r"] {
                    let error = Command::try_parse_from(
                        ["forest", "release"]
                            .into_iter()
                            .chain(subcommand)
                            .chain(slug)
                            .chain([option, "main", "-e", "dev"]),
                    )
                    .err()
                    .expect("release must reject a ref argument");
                    assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
                }
            }
        }
    }
}
