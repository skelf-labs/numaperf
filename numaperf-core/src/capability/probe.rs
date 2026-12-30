//! Side-effect-free probes of operations on the calling thread's own resources.

#[cfg(target_os = "linux")]
use std::io;

#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum Operation {
    MemoryBinding,
    CpuAffinity,
}

/// Pure errno-to-diagnostic mapping; EPERM does not imply a kernel capability requirement.
#[cfg(target_os = "linux")]
fn failure_message(operation: Operation, errno: Option<i32>) -> &'static str {
    match (operation, errno) {
        (Operation::MemoryBinding, Some(libc::EPERM)) =>
            "strict memory binding blocked (EPERM), likely by seccomp; Docker's default profile allows it with CAP_SYS_NICE (--cap-add SYS_NICE), or use a custom seccomp profile allowing get_mempolicy/mbind",
        (Operation::CpuAffinity, Some(libc::EPERM)) =>
            "strict CPU affinity blocked (EPERM), likely by seccomp; allow sched_getaffinity/sched_setaffinity in the seccomp profile (own-thread affinity needs no capability)",
        (Operation::MemoryBinding, Some(libc::ENOSYS)) =>
            "strict memory binding unavailable: get_mempolicy/mbind not implemented (ENOSYS)",
        (Operation::CpuAffinity, Some(libc::ENOSYS)) =>
            "strict CPU affinity unavailable: sched_getaffinity/sched_setaffinity not implemented (ENOSYS)",
        (Operation::MemoryBinding, _) => "strict memory binding unavailable: get_mempolicy/mbind probe failed",
        (Operation::CpuAffinity, _) => "strict CPU affinity unavailable: sched_getaffinity/sched_setaffinity probe failed",
    }
}

#[cfg(target_os = "linux")]
pub(super) fn memory_binding() -> Result<(), &'static str> {
    probe_memory_binding().map_err(|e| failure_message(Operation::MemoryBinding, e.raw_os_error()))
}

#[cfg(target_os = "linux")]
pub(super) fn cpu_affinity() -> Result<(), &'static str> {
    probe_cpu_affinity().map_err(|e| failure_message(Operation::CpuAffinity, e.raw_os_error()))
}

#[cfg(not(target_os = "linux"))]
pub(super) fn memory_binding() -> Result<(), &'static str> {
    Err("strict memory binding unavailable: probing is only supported on Linux")
}

#[cfg(not(target_os = "linux"))]
pub(super) fn cpu_affinity() -> Result<(), &'static str> {
    Err("strict CPU affinity unavailable: probing is only supported on Linux")
}

#[cfg(target_os = "linux")]
fn probe_memory_binding() -> io::Result<()> {
    // Query allowed nodes rather than assuming node 0 is online and in our cpuset.
    // Linux requires room for all supported node IDs, not just the online nodes.
    let mut nodes = vec![0 as libc::c_ulong; 16];
    let maxnode = loop {
        let maxnode = (nodes.len() * libc::c_ulong::BITS as usize) as libc::c_ulong;
        // MPOL_F_MEMS_ALLOWED from linux/mempolicy.h (not exposed by libc).
        const MPOL_F_MEMS_ALLOWED: libc::c_ulong = 1 << 2;
        // SAFETY: nodes has maxnode bits of writable storage; the other pointers
        // are unused with MPOL_F_MEMS_ALLOWED. This does not change thread policy.
        let ret = unsafe {
            libc::syscall(
                libc::SYS_get_mempolicy,
                std::ptr::null_mut::<libc::c_int>(),
                nodes.as_mut_ptr(),
                maxnode,
                std::ptr::null_mut::<libc::c_void>(),
                MPOL_F_MEMS_ALLOWED,
            )
        };
        if ret == 0 {
            break maxnode;
        }
        let error = io::Error::last_os_error();
        if error.raw_os_error() != Some(libc::EINVAL) || maxnode >= 1 << 20 {
            return Err(error);
        }
        nodes.resize(nodes.len() * 2, 0);
    };
    if nodes.iter().all(|&word| word == 0) {
        return Err(io::Error::from_raw_os_error(libc::EINVAL));
    }

    // One page, untouched: no existing pages to migrate and no thread-wide policy changes.
    // SAFETY: sysconf takes no pointers and _SC_PAGESIZE is a valid query.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if page_size <= 0 {
        return Err(io::Error::last_os_error());
    }
    let len = page_size as usize;
    // SAFETY: anonymous private mapping, no fixed address or file descriptor.
    let ptr = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if ptr == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: ptr/len describe our live mapping; nodes contains maxnode bits.
    // No migration flags are used, so no capability is required.
    let ret = unsafe {
        libc::syscall(
            libc::SYS_mbind,
            ptr,
            len,
            libc::MPOL_BIND,
            nodes.as_ptr(),
            maxnode,
            0u32,
        )
    };
    // Capture errno before munmap can change it. Always unmap, including on EPERM.
    let result = if ret == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    };
    // SAFETY: this is exactly the mapping we own; no references to it escape.
    if unsafe { libc::munmap(ptr, len) } != 0 {
        return Err(io::Error::last_os_error());
    }
    result
}

#[cfg(target_os = "linux")]
fn probe_cpu_affinity() -> io::Result<()> {
    let mask = current_affinity()?;
    // SAFETY: mask contains the current thread's full affinity mask. Setting it
    // back tests the syscall without restricting or widening the allowed CPUs.
    let ret = unsafe { libc::sched_setaffinity(0, std::mem::size_of_val(&mask), &mask) };
    if ret != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn current_affinity() -> io::Result<libc::cpu_set_t> {
    // SAFETY: all-zero is a valid cpu_set_t; sched_getaffinity fills the mask.
    let mut mask: libc::cpu_set_t = unsafe { std::mem::zeroed() };
    // SAFETY: mask is writable storage of the supplied size, pid 0 is this thread.
    if unsafe { libc::sched_getaffinity(0, std::mem::size_of_val(&mask), &mut mask) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(mask)
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;

    #[test]
    fn eperm_messages_explain_seccomp() {
        let memory = failure_message(Operation::MemoryBinding, Some(libc::EPERM));
        assert!(memory.contains("blocked (EPERM), likely by seccomp"));
        assert!(memory.contains("CAP_SYS_NICE (--cap-add SYS_NICE)"));
        assert!(memory.contains("custom seccomp profile"));
        assert!(!memory.contains("CAP_SYS_ADMIN"));

        let affinity = failure_message(Operation::CpuAffinity, Some(libc::EPERM));
        assert!(affinity.contains("blocked (EPERM), likely by seccomp"));
        assert!(affinity.contains("own-thread affinity needs no capability"));
    }

    #[test]
    fn other_errors_do_not_claim_seccomp_blocking() {
        for operation in [Operation::MemoryBinding, Operation::CpuAffinity] {
            assert!(failure_message(operation, Some(libc::ENOSYS)).contains("not implemented"));
            for errno in [Some(libc::EINVAL), Some(libc::ENOMEM), None] {
                let message = failure_message(operation, errno);
                assert!(message.contains("probe failed"));
                assert!(!message.contains("seccomp"));
            }
        }
    }

    // A normal Linux CI runner must pass the real probes, even without capability
    // bits. Restricted containers may return EPERM; only accept that when seccomp
    // is actually active. Unexpected errors (including a bad nodemask) still fail.
    fn assert_available_unless_seccomp_blocks(result: io::Result<()>) -> bool {
        if let Err(error) = result {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            assert_eq!(error.raw_os_error(), Some(libc::EPERM), "{error}");
            assert!(
                status.lines().any(|line| {
                    line.strip_prefix("Seccomp:")
                        .is_some_and(|mode| mode.trim() == "2")
                }),
                "EPERM without seccomp: {error}"
            );
            eprintln!("probe blocked by this runner's seccomp filter: {error}");
            return false;
        }
        true
    }

    #[test]
    fn memory_binding_is_available_without_extra_capabilities() {
        let available = assert_available_unless_seccomp_blocks(probe_memory_binding());
        let (caps, missing) = crate::Capabilities::detect_with_diagnostics();
        assert_eq!(caps.strict_memory_binding, available);
        assert_eq!(caps.supports_hard_mode(), missing.is_empty());
        if !available {
            assert!(missing.contains(&failure_message(
                Operation::MemoryBinding,
                Some(libc::EPERM)
            )));
        }
    }

    #[test]
    fn cpu_affinity_is_available_and_preserves_mask() {
        let before = current_affinity().expect("read original affinity");
        let available = assert_available_unless_seccomp_blocks(probe_cpu_affinity());
        assert_eq!(crate::Capabilities::detect().strict_cpu_affinity, available);
        let after = current_affinity().expect("read affinity after probe");
        for cpu in 0..libc::CPU_SETSIZE as usize {
            // SAFETY: cpu is within CPU_SETSIZE and both masks are initialized.
            assert_eq!(unsafe { libc::CPU_ISSET(cpu, &before) }, unsafe {
                libc::CPU_ISSET(cpu, &after)
            });
        }
    }
}
