use std::{os::unix::fs::PermissionsExt, sync::OnceLock};

pub fn install() {
    static DIR: OnceLock<tempfile::TempDir> = OnceLock::new();
    let dir = DIR.get_or_init(|| {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("bwrap");
        std::fs::write(&path, "#!/bin/sh\nfor arg do case \"$arg\" in *.nova-probe.*) exit 0 ;; esac; done\nwhile [ $# -gt 0 ]; do case \"$1\" in --chdir) cd \"$2\" || exit 1; shift 2 ;; --) shift; exec \"$@\" ;; *) shift ;; esac; done\nexit 1\n").unwrap();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        dir
    });
    nova_core::brain::use_test_bwrap(dir.path().join("bwrap"));
}
