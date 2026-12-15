use super::*;

fn file<'a>(path: &'a str, content: &'a [u8]) -> File<'a> {
    File {
        path,
        category: Category::Deployment,
        environment: "hubspot",
        destination: "^hubspot$",
        content,
    }
}

#[test]
fn a_prepared_spec_has_the_same_wire_digest_on_both_sides() {
    let spec = File {
        path: "forest.cue",
        category: Category::Spec,
        environment: "",
        destination: "",
        content: b"project: foo\n",
    };
    assert_eq!(
        commit([spec]).unwrap(),
        [
            0x55, 0xd0, 0x01, 0xc1, 0x8c, 0xee, 0xf6, 0x76, 0xca, 0xbd, 0xb0, 0xb5, 0x4b, 0x28,
            0x83, 0xa6, 0x4d, 0x2e, 0xa7, 0x27, 0xeb, 0xe6, 0x0b, 0x9e, 0x58, 0x40, 0xf3, 0x7d,
            0xed, 0xbe, 0x5c, 0xef,
        ]
    );
}

#[test]
fn reordering_files_preserves_identity_but_removing_or_reattributing_them_does_not() {
    let main = || file("hubspot/root/main.tf", b"resource \0{}\n");
    let spec = || File {
        category: Category::Spec,
        ..file("forest.cue", b"project: foo\n")
    };
    let digest = commit([main(), spec()]).unwrap();
    assert_eq!(commit([spec(), main()]).unwrap(), digest);
    assert_ne!(commit([main()]).unwrap(), digest);
    for changed in [
        File {
            content: b"resource \0{}\r\n",
            ..main()
        },
        File {
            path: "hubspot/root/main.tf.json",
            ..main()
        },
        File {
            destination: "^other$",
            ..main()
        },
        File {
            environment: "other",
            ..main()
        },
        File {
            category: Category::Attachment,
            ..main()
        },
    ] {
        assert_ne!(commit([changed, spec()]).unwrap(), digest);
    }
}

#[test]
fn an_ambiguous_or_escaping_extraction_path_is_never_committed() {
    for path in [
        "/main.tf",
        "../main.tf",
        "root/../main.tf",
        "root//main.tf",
        "root/./main.tf",
        "C:main.tf",
        "root\\main.tf",
        "root/secret\0.tf",
    ] {
        assert_eq!(
            commit([file(path, b"")]),
            Err(InvalidArtifact::InvalidIdentity),
            "{path:?}"
        );
    }
    let dup = File {
        category: Category::Attachment,
        ..file("main.tf", b"attachment")
    };
    assert_eq!(
        commit([file("main.tf", b"source"), dup]),
        Err(InvalidArtifact::ConflictingPath)
    );
    assert_eq!(
        commit([
            file("a", b"file"),
            file("a-1", b"file"),
            file("a/root/main.tf", b"")
        ]),
        Err(InvalidArtifact::ConflictingPath)
    );
}

#[test]
fn refusing_an_oversized_artifact_never_digests_a_partial_set() {
    assert_eq!(commit([]), Err(InvalidArtifact::Empty));
    let too_many = (0..=MAX_FILES).map(|_| file("main.tf", b""));
    assert_eq!(commit(too_many), Err(InvalidArtifact::Limit));

    let chunk = vec![0; MAX_BODY_BYTES / 32];
    let names: Vec<_> = (0..=32).map(|i| format!("tf/{i}.tf")).collect();
    let all = || names.iter().map(|name| file(name, &chunk));
    assert!(commit(all().take(32)).is_ok());
    assert_eq!(commit(all()), Err(InvalidArtifact::Limit));
}
