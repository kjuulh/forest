use std::path::Path;

use anyhow::Result;

#[cfg(unix)]
pub(super) fn read_pair(dir: &Path) -> Result<(String, String)> {
    use std::{fs::File, io::Read, path::Component};

    use anyhow::ensure;
    use rustix::fs::{Mode, OFlags, open, openat};

    // Walk from a pinned directory, not a canonicalized string. Neither a renamed
    // parent nor a symlink substitution may redirect either read.
    let flags = OFlags::RDONLY | OFlags::CLOEXEC | OFlags::NOFOLLOW;
    let directory = flags | OFlags::DIRECTORY;
    let mut parent = open(
        if dir.is_absolute() { "/" } else { "." },
        directory,
        Mode::empty(),
    )?;
    for component in dir.components() {
        match component {
            Component::CurDir | Component::RootDir => continue,
            Component::Normal(name) => parent = openat(&parent, name, directory, Mode::empty())?,
            _ => anyhow::bail!("use an adoption directory without parent traversal"),
        }
    }
    let child = |name: &str| -> Result<File> {
        let file = File::from(openat(
            &parent,
            name,
            flags | OFlags::NONBLOCK,
            Mode::empty(),
        )?);
        ensure!(file.metadata()?.is_file(), "expected a regular {name}");
        Ok(file)
    };
    let mut cue = child(super::CUE)?;
    let mut overlay = child(super::OVERRIDE)?;
    let mut project = String::new();
    let mut config = String::new();
    cue.read_to_string(&mut project)?;
    overlay.read_to_string(&mut config)?;
    Ok((project, config))
}

#[cfg(not(unix))]
pub(super) fn read_pair(_: &Path) -> Result<(String, String)> {
    anyhow::bail!("adoption requires Unix directory handles")
}

#[cfg(all(test, unix))]
mod tests {
    use std::{fs, os::unix::fs::symlink};

    use super::read_pair;

    #[test]
    fn adoption_rejects_directory_aliases_and_linked_or_nonregular_inputs() {
        let tmp = tempfile::tempdir().unwrap();
        let base = tmp.path().canonicalize().unwrap();
        let dir = base.join("reviewed");
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("forest.cue"), "project").unwrap();
        fs::write(dir.join("forest_override.tf"), "overlay").unwrap();
        assert_eq!(
            read_pair(&dir).unwrap(),
            ("project".into(), "overlay".into())
        );
        symlink(&dir, base.join("alias")).unwrap();
        symlink(&base, base.join("parent")).unwrap();
        assert!(read_pair(&base.join("alias")).is_err());
        assert!(read_pair(&base.join("parent/reviewed")).is_err());
        for name in ["forest.cue", "forest_override.tf"] {
            let path = dir.join(name);
            let saved = base.join(name);
            fs::rename(&path, &saved).unwrap();
            symlink(&saved, &path).unwrap();
            assert!(read_pair(&dir).is_err());
            fs::remove_file(&path).unwrap();
            fs::create_dir(&path).unwrap();
            assert!(read_pair(&dir).is_err());
            fs::remove_dir(&path).unwrap();
            fs::rename(saved, path).unwrap();
        }
    }
}
