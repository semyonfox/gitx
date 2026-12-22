use super::{RefSpec, Source};

#[test]
fn parses_github_ref() {
    let source = Source::parse("github:owner/repo@main").unwrap();

    match source {
        Source::Github {
            owner,
            repo,
            remote,
            reference,
            ..
        } => {
            assert_eq!(owner, "owner");
            assert_eq!(repo, "repo");
            assert_eq!(remote, "https://github.com/owner/repo.git");
            assert_eq!(reference, Some(RefSpec::Named("main".to_string())));
        }
        other => panic!("unexpected source: {other:?}"),
    }
}

#[test]
fn parses_github_commit() {
    let commit = "AbC1234567".repeat(4);
    let source = Source::parse(&format!("github:owner/repo#{commit}")).unwrap();

    assert_eq!(
        source.resolved_commit(),
        Some(commit.to_lowercase().as_str())
    );
    assert_eq!(source.requested_ref(), None);
    assert!(Source::parse("github:owner/repo#abc1234").is_err());
}

#[test]
fn parses_ssh_git_ref_without_confusing_user_at_host() {
    let source = Source::parse("git@github.com:owner/repo.git@main").unwrap();

    match source {
        Source::Git {
            remote, reference, ..
        } => {
            assert_eq!(remote, "git@github.com:owner/repo.git");
            assert_eq!(reference, Some(RefSpec::Named("main".to_string())));
        }
        other => panic!("unexpected source: {other:?}"),
    }
}

#[test]
fn parses_scoped_npm_package() {
    let source = Source::parse("npm:@eslint/js@9.30.0").unwrap();

    match source {
        Source::Npm {
            package, version, ..
        } => {
            assert_eq!(package, "@eslint/js");
            assert_eq!(version.as_deref(), Some("9.30.0"));
        }
        other => panic!("unexpected source: {other:?}"),
    }
}

#[test]
fn parses_gitlab_subgroup_and_codeberg_shorthand_as_git_sources() {
    let gitlab = Source::parse("gitlab:group/subgroup/tool@main").unwrap();
    assert_eq!(
        gitlab.resolved_remote(),
        Some("https://gitlab.com/group/subgroup/tool.git")
    );
    assert_eq!(gitlab.requested_ref(), Some("main"));

    let commit = "a".repeat(40);
    let codeberg = Source::parse(&format!("codeberg:owner/tool#{commit}")).unwrap();
    assert_eq!(
        codeberg.resolved_remote(),
        Some("https://codeberg.org/owner/tool.git")
    );
    assert_eq!(codeberg.resolved_commit(), Some(commit.as_str()));
}

#[test]
fn empty_refs_are_rejected_instead_of_kept_in_the_remote() {
    for input in [
        "github:owner/repo@",
        "github:owner/repo#",
        "https://example.test/tool.git@",
        "https://example.test/tool.git#",
    ] {
        assert!(Source::parse(input).is_err(), "{input}");
    }
}

#[test]
fn local_paths_are_resolved_by_shape_and_canonicalised() {
    let temp = tempfile::tempdir().unwrap();
    let checkout = temp.path().join("tool.git");
    std::fs::create_dir(&checkout).unwrap();
    let bare = temp.path().join("bare.git");
    std::fs::create_dir_all(bare.join("objects")).unwrap();
    std::fs::write(bare.join("HEAD"), "ref: refs/heads/main\n").unwrap();

    let local = Source::parse(checkout.to_str().unwrap()).unwrap();
    assert_eq!(local.local_path(), Some(&checkout));

    let remote = Source::parse(&format!("{}@main", bare.display())).unwrap();
    let canonical = bare.canonicalize().unwrap();
    let canonical = super::file_url(canonical.to_str().unwrap());
    assert_eq!(remote.resolved_remote(), Some(canonical.as_str()));
    #[cfg(windows)]
    assert!(canonical.starts_with("file:///") && !canonical.contains('\\'));
    assert_eq!(remote.requested_ref(), Some("main"));

    // a bare name never matches a path in the current directory, but a
    // relative path with a separator does when the directory exists
    assert!(Source::parse("src").is_err());
    assert_eq!(
        Source::parse("src/install").unwrap().kind(),
        super::SourceKind::Local
    );
    assert!(Source::parse("src/missing").is_err());
}

#[test]
fn parses_gitea_and_forgejo_instances_as_git_sources() {
    for (input, remote, reference) in [
        (
            "gitea:git.example.com/owner/tool@v1.0.0",
            "https://git.example.com/owner/tool.git",
            Some(RefSpec::Named("v1.0.0".to_string())),
        ),
        (
            "forgejo:git.example.com:3000/owner/tool.git#0123456789abcdef0123456789abcdef01234567",
            "https://git.example.com:3000/owner/tool.git",
            Some(RefSpec::Commit(
                "0123456789abcdef0123456789abcdef01234567".to_string(),
            )),
        ),
        (
            "gitea:http://10.0.0.5:3080/owner/tool@feature/x",
            "http://10.0.0.5:3080/owner/tool.git",
            Some(RefSpec::Named("feature/x".to_string())),
        ),
        (
            "gitea:example.com/forge/owner/tool",
            "https://example.com/forge/owner/tool.git",
            None,
        ),
    ] {
        let source = Source::parse(input).unwrap();
        assert_eq!(source.resolved_remote(), Some(remote), "{input}");
        assert_eq!(source.reference(), reference.as_ref(), "{input}");
    }

    for input in [
        "gitea:owner/tool",
        "gitea:ftp://example.com/owner/tool",
        "gitea:user@example.com/owner/tool@main",
        "gitea:example.com/owner/../tool",
        "codeberg:group/subgroup/tool",
    ] {
        assert!(Source::parse(input).is_err(), "{input}");
    }
}

#[test]
fn parses_tarball_urls_as_npm_sources() {
    for (input, package) in [
        (
            "https://example.com/releases/tool-1.0.0.tgz",
            "https://example.com/releases/tool-1.0.0.tgz",
        ),
        (
            "https://example.com/tool.tar.gz#sha512-abc",
            "https://example.com/tool.tar.gz#sha512-abc",
        ),
        (
            "npm:https://example.com/download?id=1",
            "https://example.com/download?id=1",
        ),
    ] {
        let source = Source::parse(input).unwrap();
        assert_eq!(source.npm_package(), Some(package), "{input}");
        assert_eq!(source.npm_version(), None, "{input}");
    }

    assert!(Source::parse("https://example.com/owner/tool").is_err());
}
