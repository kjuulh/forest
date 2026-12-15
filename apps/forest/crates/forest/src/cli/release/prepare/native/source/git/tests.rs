use super::*;

fn run(repo: &Path, args: &[&str]) -> String {
    let result = git()
        .current_dir(repo)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_DATE", "2000-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2000-01-01T00:00:00Z")
        .args([
            "-c",
            "user.name=Forest",
            "-c",
            "user.email=test@example.org",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    String::from_utf8(result.stdout).unwrap().trim_end().into()
}

fn commit(repo: &Path, format: &str) -> String {
    run(repo, &["init", "-q", &format!("--object-format={format}")]);
    std::fs::write(repo.join("main.tf"), "").unwrap();
    run(repo, &["add", "main.tf"]);
    let root = run(repo, &["write-tree"]);
    run(repo, &["commit-tree", &root, "-m", "test"])
}

#[test]
fn only_the_full_lowercase_storage_id_can_select_a_commit() {
    for (format, wrong_length) in [("sha1", 64), ("sha256", 40)] {
        let repo = tempfile::tempdir().unwrap();
        let repo = repo.path();
        let oid = commit(repo, format);
        assert!(tree(repo, &oid).unwrap().has("main.tf"));
        assert!(tree(repo, &oid.to_ascii_uppercase()).is_err());
        if format == "sha256" {
            let short = &oid[..40];
            assert_eq!(run(repo, &["cat-file", "-t", short]), "commit");
            assert!(tree(repo, short).is_err());
        }
        let name = "a".repeat(wrong_length);
        run(repo, &["update-ref", &format!("refs/heads/{name}"), &oid]);
        assert_eq!(run(repo, &["cat-file", "-t", &name]), "commit");
        assert!(tree(repo, &name).is_err());
    }
}

#[test]
fn a_tag_id_cannot_be_substituted_for_its_target_commit() {
    let repo = tempfile::tempdir().unwrap();
    let repo = repo.path();
    let oid = commit(repo, "sha1");
    run(repo, &["tag", "-a", "reviewed", "-m", "tag", &oid]);
    let tag = run(repo, &["rev-parse", "refs/tags/reviewed"]);
    assert!(tree(repo, &tag).is_err());
}
