// SPDX-License-Identifier: AGPL-3.0-or-later
//! Install the process boundary before reading any input. The CLI is a
//! dedicated, single-threaded process here. Later threads inherit the filter.
use libc::{self as sys, sock_filter, sock_fprog};
use std::{mem::offset_of, time::Duration};

const UNAVAILABLE: &str = "offline archive isolation is unavailable";

// Linux audit.h combines ELF machine IDs with the little-endian and 64-bit flags.
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;

fn filter() -> Vec<sock_filter> {
    let op = |code: u32, k: u32, jt, jf| sock_filter {
        code: code as u16,
        jt,
        jf,
        k,
    };
    let load = sys::BPF_LD | sys::BPF_W | sys::BPF_ABS;
    let equals = sys::BPF_JMP | sys::BPF_JEQ | sys::BPF_K;
    let end = |result| op(sys::BPF_RET | sys::BPF_K, result, 0, 0);
    let mut program = vec![
        op(load, offset_of!(sys::seccomp_data, arch) as u32, 0, 0),
        op(equals, ARCH, 1, 0),
        end(sys::SECCOMP_RET_KILL_PROCESS),
        op(load, offset_of!(sys::seccomp_data, nr) as u32, 0, 0),
        // Also reject x32 syscall numbers.
        op(sys::BPF_JMP | sys::BPF_JGE | sys::BPF_K, 0x4000_0000, 0, 1),
        end(sys::SECCOMP_RET_KILL_PROCESS),
    ];
    for number in [
        sys::SYS_socket,
        sys::SYS_socketpair,
        sys::SYS_connect,
        sys::SYS_bind,
        sys::SYS_listen,
        sys::SYS_accept,
        sys::SYS_accept4,
        sys::SYS_sendto,
        sys::SYS_sendmsg,
        sys::SYS_sendmmsg,
        sys::SYS_recvfrom,
        sys::SYS_recvmsg,
        sys::SYS_recvmmsg,
        sys::SYS_io_uring_setup,
        sys::SYS_io_uring_enter,
        sys::SYS_io_uring_register,
        sys::SYS_execve,
        sys::SYS_execveat,
    ] {
        program.push(op(equals, number as u32, 0, 1));
        program.push(end(sys::SECCOMP_RET_ERRNO | sys::EPERM as u32));
    }
    program.push(end(sys::SECCOMP_RET_ALLOW));
    program
}

pub(super) fn enter() -> Result<u32, &'static str> {
    let mut program = filter();
    let rules = sock_fprog {
        len: program.len() as u16,
        filter: program.as_mut_ptr(),
    };
    // SAFETY: Each limit is a full rlimit and both program and rules stay live
    // while the kernel copies the BPF. No pointer is retained after prctl.
    unsafe {
        for (resource, limit) in [
            (sys::RLIMIT_CORE, 0),
            (sys::RLIMIT_AS, 1024 * 1024 * 1024),
            (sys::RLIMIT_CPU, 12),
        ] {
            let limits = sys::rlimit {
                rlim_cur: limit,
                rlim_max: limit,
            };
            if sys::setrlimit(resource, &limits) != 0 {
                return Err(UNAVAILABLE);
            }
        }
        if sys::prctl(sys::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
            || sys::prctl(sys::PR_SET_SECCOMP, sys::SECCOMP_MODE_FILTER, &rules) != 0
        {
            return Err(UNAVAILABLE);
        }
    }
    std::thread::Builder::new()
        .spawn(|| {
            std::thread::sleep(Duration::from_secs(15));
            std::process::exit(124);
        })
        .map_err(|_| UNAVAILABLE)?;
    // SAFETY: geteuid has no parameters or preconditions.
    Ok(unsafe { sys::geteuid() })
}

#[test]
fn socket_creation_is_blocked_in_the_archive_process_and_its_workers() {
    // Avoid installing limits in the rest of the test runner.
    if std::env::var_os("WARC_TEST_ISOLATED").is_none() {
        let result=std::process::Command::new(std::env::current_exe().unwrap())
            .env_clear()
            .env("WARC_TEST_ISOLATED","1")
            .args(["--exact","warc::isolation::socket_creation_is_blocked_in_the_archive_process_and_its_workers","--nocapture"])
            .output().unwrap();
        assert!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stdout)
        );
        assert!(String::from_utf8_lossy(&result.stdout).contains("1 passed"));
        return;
    }
    enter().unwrap();
    let blocked = || {
        let err = std::net::TcpListener::bind("127.0.0.1:0").unwrap_err();
        assert_eq!(err.raw_os_error(), Some(sys::EPERM));
        let err = std::net::UdpSocket::bind("127.0.0.1:0").unwrap_err();
        assert_eq!(err.raw_os_error(), Some(sys::EPERM));
    };
    blocked();
    std::thread::spawn(blocked).join().unwrap();
}
