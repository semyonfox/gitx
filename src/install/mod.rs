pub(crate) mod legacy;
mod paths;

pub(crate) use paths::InstallPaths;

#[cfg(all(test, unix))]
mod tests {
    use std::{env, fs, os::unix::fs::symlink};

    use super::paths::InstallPaths;

    #[test]
    fn rejects_install_roots_symlinked_to_the_current_directory() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        symlink(env::current_dir().unwrap(), &root).unwrap();

        let paths = InstallPaths { home: root };
        assert!(paths.ensure_dirs().is_err());
    }

    #[test]
    fn rejects_managed_directory_symlinks_that_escape_the_install_root() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().join("home");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&home).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, home.join("bin")).unwrap();
        let paths = InstallPaths { home };

        assert!(paths.ensure_dirs().is_err());
        assert!(fs::read_dir(outside).unwrap().next().is_none());
    }
}
