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
fn a_zip_size_is_checked_before_reading_the_body_or_allocating() {
    let files = vec![("asset.zip", "abc")];
    let mut blob = format!("abc blob {MAX_ZIP_BYTES}\n").into_bytes();
    blob.resize(blob.len() + MAX_ZIP_BYTES, 0xff);
    blob.push(b'\n');
    let mut actual = Vec::new();
    copy_blobs(Vec::new(), &blob[..], files.clone(), &mut |_, bytes| {
        actual.extend_from_slice(bytes);
        Ok(())
    })
    .unwrap();
    assert_eq!(actual, vec![0xff; MAX_ZIP_BYTES]);
    for size in [0, MAX_ZIP_BYTES + 1, usize::MAX] {
        let header = format!("abc blob {size}\n");
        let err = copy_blobs(Vec::new(), header.as_bytes(), files.clone(), &mut |_, _| {
            panic!("invalid body reached staging")
        })
        .unwrap_err();
        assert!(err.to_string().contains("64 KiB"));
    }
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
