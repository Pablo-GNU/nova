#[cfg(unix)]
pub(super) fn exit_signal(status: &std::process::ExitStatus) -> Option<String> {
    use std::os::unix::process::ExitStatusExt;
    status.signal().map(signal_name)
}

// Real-time signals and other unnamed numbers are reported as SIG<n>.
// Aliases use SIGIO rather than SIGPOLL, and SIGABRT rather than SIGIOT.
#[cfg(unix)]
fn signal_name(signal: i32) -> String {
    use rustix::process::Signal;
    let names = [
        (Signal::HUP, "SIGHUP"),
        (Signal::INT, "SIGINT"),
        (Signal::QUIT, "SIGQUIT"),
        (Signal::ILL, "SIGILL"),
        (Signal::TRAP, "SIGTRAP"),
        (Signal::ABORT, "SIGABRT"),
        (Signal::BUS, "SIGBUS"),
        (Signal::FPE, "SIGFPE"),
        (Signal::KILL, "SIGKILL"),
        (Signal::USR1, "SIGUSR1"),
        (Signal::SEGV, "SIGSEGV"),
        (Signal::USR2, "SIGUSR2"),
        (Signal::PIPE, "SIGPIPE"),
        (Signal::ALARM, "SIGALRM"),
        (Signal::TERM, "SIGTERM"),
        (Signal::CHILD, "SIGCHLD"),
        (Signal::CONT, "SIGCONT"),
        (Signal::STOP, "SIGSTOP"),
        (Signal::TSTP, "SIGTSTP"),
        (Signal::TTIN, "SIGTTIN"),
        (Signal::TTOU, "SIGTTOU"),
        (Signal::URG, "SIGURG"),
        (Signal::XCPU, "SIGXCPU"),
        (Signal::XFSZ, "SIGXFSZ"),
        (Signal::VTALARM, "SIGVTALRM"),
        (Signal::PROF, "SIGPROF"),
        (Signal::WINCH, "SIGWINCH"),
        (Signal::SYS, "SIGSYS"),
        #[cfg(not(any(target_os = "haiku", target_os = "vita")))]
        (Signal::IO, "SIGIO"),
        #[cfg(any(
            target_os = "linux",
            target_os = "android",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "aix",
            target_os = "nto",
            target_os = "cygwin"
        ))]
        (Signal::POWER, "SIGPWR"),
        #[cfg(all(
            any(target_os = "linux", target_os = "android"),
            not(any(
                target_arch = "mips",
                target_arch = "mips64",
                target_arch = "sparc",
                target_arch = "sparc64"
            ))
        ))]
        (Signal::STKFLT, "SIGSTKFLT"),
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly",
            target_os = "solaris",
            target_os = "illumos",
            target_os = "aix",
            all(
                any(target_os = "linux", target_os = "android"),
                any(
                    target_arch = "mips",
                    target_arch = "mips64",
                    target_arch = "sparc",
                    target_arch = "sparc64"
                )
            )
        ))]
        (Signal::EMT, "SIGEMT"),
        #[cfg(any(
            target_os = "macos",
            target_os = "ios",
            target_os = "freebsd",
            target_os = "openbsd",
            target_os = "netbsd",
            target_os = "dragonfly"
        ))]
        (Signal::INFO, "SIGINFO"),
        #[cfg(target_os = "freebsd")]
        (Signal::THR, "SIGTHR"),
        #[cfg(target_os = "freebsd")]
        (Signal::LIBRT, "SIGLIBRT"),
    ];
    names
        .iter()
        .find(|(known, _)| known.as_raw() == signal)
        .map_or_else(|| format!("SIG{signal}"), |(_, name)| (*name).into())
}

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod signal_tests {
    use super::signal_name;

    #[test]
    fn all_linux_signal_names() {
        let names = [
            "SIGHUP",
            "SIGINT",
            "SIGQUIT",
            "SIGILL",
            "SIGTRAP",
            "SIGABRT",
            "SIGBUS",
            "SIGFPE",
            "SIGKILL",
            "SIGUSR1",
            "SIGSEGV",
            "SIGUSR2",
            "SIGPIPE",
            "SIGALRM",
            "SIGTERM",
            "SIGSTKFLT",
            "SIGCHLD",
            "SIGCONT",
            "SIGSTOP",
            "SIGTSTP",
            "SIGTTIN",
            "SIGTTOU",
            "SIGURG",
            "SIGXCPU",
            "SIGXFSZ",
            "SIGVTALRM",
            "SIGPROF",
            "SIGWINCH",
            "SIGIO",
            "SIGPWR",
            "SIGSYS",
        ];
        for (index, name) in names.iter().enumerate() {
            assert_eq!(signal_name(index as i32 + 1), *name);
        }
        assert_eq!(signal_name(0), "SIG0");
        assert_eq!(signal_name(34), "SIG34");
        assert_eq!(signal_name(999), "SIG999");
    }
}
#[cfg(not(unix))]
pub(super) fn exit_signal(_: &std::process::ExitStatus) -> Option<String> {
    None
}
