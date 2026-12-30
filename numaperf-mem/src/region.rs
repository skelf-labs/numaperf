//! NUMA memory region.

use std::slice;

use numaperf_core::{EnforcementLevel, HardMode, NumaError};

use crate::huge::HugePageMode;
use crate::policy::MemPolicy;
use crate::prefault::Prefault;
use crate::syscall;

/// A memory region with explicit NUMA placement.
///
/// `NumaRegion` owns a contiguous block of memory that has been allocated
/// with a specific NUMA policy. The memory is automatically unmapped when
/// the region is dropped.
///
/// # Thread Safety
///
/// `NumaRegion` is `Send` but not `Sync`. You can transfer ownership to
/// another thread, but concurrent access requires external synchronization.
///
/// # Example
///
/// ```no_run
/// use numaperf_mem::{NumaRegion, MemPolicy, HugePageMode, Prefault};
/// use numaperf_core::NodeId;
///
/// // Allocate 64 MB on node 0
/// let mut region = NumaRegion::anon(
///     64 * 1024 * 1024,
///     MemPolicy::Preferred(NodeId::new(0)),
///     HugePageMode::TransparentOn,
///     Prefault::Touch,
/// )?;
///
/// // Write to the region
/// let slice = region.as_mut_slice();
/// slice[0] = 42;
/// # Ok::<(), numaperf_core::NumaError>(())
/// ```
pub struct NumaRegion {
    ptr: *mut u8,
    /// Length requested by the caller.
    len: usize,
    /// Length of the underlying mapping, used to unmap it.
    mapped_len: usize,
    policy: MemPolicy,
    enforcement: EnforcementLevel,
}

impl NumaRegion {
    /// Allocate an anonymous NUMA region with the specified policy.
    ///
    /// This uses soft mode by default, which will succeed even if the
    /// policy cannot be strictly enforced.
    ///
    /// # Arguments
    ///
    /// * `size` - The size of the region in bytes
    /// * `policy` - The NUMA memory policy to apply
    /// * `huge` - Huge page mode
    /// * `prefault` - Whether and how to prefault pages
    ///
    /// # Errors
    ///
    /// Returns an error if memory allocation fails.
    pub fn anon(
        size: usize,
        policy: MemPolicy,
        huge: HugePageMode,
        prefault: Prefault,
    ) -> Result<Self, NumaError> {
        Self::anon_with_mode(size, policy, huge, prefault, HardMode::Soft)
    }

    /// Allocate an anonymous NUMA region with explicit hard/soft mode.
    ///
    /// # Arguments
    ///
    /// * `size` - The size of the region in bytes
    /// * `policy` - The NUMA memory policy to apply
    /// * `huge` - Huge page mode
    /// * `prefault` - Whether and how to prefault pages
    /// * `mode` - Hard or soft enforcement mode
    ///
    /// # Errors
    ///
    /// In soft mode, returns an error only if allocation fails.
    /// In hard mode, also returns an error if the policy cannot be enforced.
    pub fn anon_with_mode(
        size: usize,
        policy: MemPolicy,
        huge: HugePageMode,
        prefault: Prefault,
        mode: HardMode,
    ) -> Result<Self, NumaError> {
        if size == 0 {
            return Err(NumaError::invalid_argument("size cannot be zero"));
        }

        // Allocate memory
        let result = syscall::mmap_anon(size, huge)?;

        Self::from_mapping(result, size, policy, huge, prefault, mode)
    }

    /// Bind and prefault a fresh mapping, taking ownership of it.
    fn from_mapping(
        result: syscall::MmapResult,
        size: usize,
        policy: MemPolicy,
        huge: HugePageMode,
        prefault: Prefault,
        mode: HardMode,
    ) -> Result<Self, NumaError> {
        // Apply NUMA policy
        let enforcement = match syscall::mbind(result.ptr, result.len, &policy) {
            Ok(level) => level,
            Err(e) => {
                if mode.is_strict() {
                    // Clean up on failure; the mapping is not returned.
                    let _ = syscall::munmap(result.ptr, result.len);
                    return Err(e);
                }

                // In soft mode, keep the mapping and continue with no
                // enforcement. The region owns it and unmaps it on drop.
                EnforcementLevel::none(format!("mbind failed: {}", e))
            }
        };

        // Check enforcement in hard mode
        if mode.is_strict() && !enforcement.is_strict() {
            let _ = syscall::munmap(result.ptr, result.len);
            return Err(NumaError::hard_mode_unavailable(
                "memory policy",
                enforcement.reason().unwrap_or("unknown reason").to_string(),
            ));
        }

        // THP advice is advisory: report a failure without failing hard mode.
        let enforcement = match result.madvise_error {
            Some(err) => with_madvise_result(enforcement, huge, Err(err)),
            None => enforcement,
        };

        // Prefault pages
        unsafe {
            prefault.execute(result.ptr, result.len, huge);
        }

        Ok(Self {
            ptr: result.ptr,
            len: size,
            mapped_len: result.len,
            policy,
            enforcement,
        })
    }

    /// Get the size of the region in bytes.
    ///
    /// This is the size requested when the region was created. For
    /// [`HugePageMode::Explicit2MB`] and [`HugePageMode::Explicit1GB`] on
    /// Linux, the underlying mapping is rounded up to a whole number of huge
    /// pages; the region keeps that rounded length internally to unmap it,
    /// while `len()` and the slices it returns cover only the requested size.
    #[inline]
    pub fn len(&self) -> usize {
        self.len
    }

    /// Check if the region is empty (size is 0).
    ///
    /// Note: This should never be true for a valid NumaRegion.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Get the memory policy applied to this region.
    #[inline]
    pub fn policy(&self) -> &MemPolicy {
        &self.policy
    }

    /// Get the enforcement level achieved for this region.
    ///
    /// If the kernel rejects the `madvise` call for
    /// [`HugePageMode::TransparentOn`] or [`HugePageMode::TransparentOff`],
    /// a strict level is downgraded to best-effort and the reason describes
    /// the failure. An already degraded level is kept and the failure is
    /// appended to its reason. This downgrade does not make
    /// [`HardMode::Strict`] fail, since hard mode applies to the memory policy.
    #[inline]
    pub fn enforcement(&self) -> &EnforcementLevel {
        &self.enforcement
    }

    /// Get the region as a byte slice.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        unsafe { slice::from_raw_parts(self.ptr, self.len) }
    }

    /// Get the region as a mutable byte slice.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { slice::from_raw_parts_mut(self.ptr, self.len) }
    }

    /// Get the raw pointer to the region.
    ///
    /// # Safety
    ///
    /// The caller must ensure proper lifetime and synchronization.
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.ptr
    }

    /// Get the raw mutable pointer to the region.
    ///
    /// # Safety
    ///
    /// The caller must ensure proper lifetime and synchronization.
    #[inline]
    pub fn as_mut_ptr(&mut self) -> *mut u8 {
        self.ptr
    }

    /// Cast the region to a slice of a specific type.
    ///
    /// # Safety
    ///
    /// The caller must ensure:
    /// - The type `T` has compatible alignment
    /// - The region size is a multiple of `size_of::<T>()`
    /// - The memory contents are valid for type `T`
    pub unsafe fn as_typed_slice<T>(&self) -> &[T] {
        let count = self.len / std::mem::size_of::<T>();
        slice::from_raw_parts(self.ptr as *const T, count)
    }

    /// Cast the region to a mutable slice of a specific type.
    ///
    /// # Safety
    ///
    /// Same requirements as `as_typed_slice`, plus the caller must ensure
    /// exclusive access.
    pub unsafe fn as_typed_slice_mut<T>(&mut self) -> &mut [T] {
        let count = self.len / std::mem::size_of::<T>();
        slice::from_raw_parts_mut(self.ptr as *mut T, count)
    }
}

/// Fold the outcome of the THP `madvise` call into the enforcement level.
fn with_madvise_result(
    enforcement: EnforcementLevel,
    huge: HugePageMode,
    result: std::io::Result<()>,
) -> EnforcementLevel {
    let Err(err) = result else {
        return enforcement;
    };
    let advice = if matches!(huge, HugePageMode::TransparentOff) {
        "MADV_NOHUGEPAGE"
    } else {
        "MADV_HUGEPAGE"
    };
    let failure = format!("madvise({}) failed: {}", advice, err);

    match enforcement {
        EnforcementLevel::Strict => EnforcementLevel::best_effort(failure),
        EnforcementLevel::BestEffort { reason } => {
            EnforcementLevel::best_effort(format!("{}; {}", reason, failure))
        }
        EnforcementLevel::None { reason } => {
            EnforcementLevel::none(format!("{}; {}", reason, failure))
        }
    }
}

impl Drop for NumaRegion {
    fn drop(&mut self) {
        // Best effort unmapping - ignore errors
        let _ = syscall::munmap(self.ptr, self.mapped_len);
    }
}

// NumaRegion can be sent to another thread
unsafe impl Send for NumaRegion {}

// NumaRegion is NOT Sync - concurrent access requires external synchronization

impl std::fmt::Debug for NumaRegion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NumaRegion")
            .field("len", &self.len)
            .field("policy", &self.policy)
            .field("enforcement", &self.enforcement)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use numaperf_core::NodeId;

    #[test]
    fn test_region_basic() {
        let region = NumaRegion::anon(
            4096 * 10,
            MemPolicy::Local,
            HugePageMode::None,
            Prefault::None,
        )
        .expect("allocation should succeed");

        assert_eq!(region.len(), 4096 * 10);
        assert!(!region.is_empty());
        assert_eq!(region.policy(), &MemPolicy::Local);
    }

    /// When mbind fails in soft mode the region must keep a valid mapping:
    /// it is prefaulted, written to and unmapped exactly once on drop.
    #[test]
    fn test_soft_mode_mbind_failure_keeps_mapping() {
        // MPOL_BIND with an empty node mask is always rejected by the kernel.
        let policy = MemPolicy::Bind(numaperf_core::NodeMask::new());
        let len = 4096 * 4;

        let mut region = NumaRegion::anon_with_mode(
            len,
            policy,
            HugePageMode::None,
            Prefault::Touch,
            HardMode::Soft,
        )
        .expect("soft mode should not fail when mbind fails");

        assert_eq!(region.len(), len);
        assert!(!region.enforcement().is_strict());

        let slice = region.as_mut_slice();
        slice.fill(0xAB);
        assert!(region.as_slice().iter().all(|&b| b == 0xAB));
        drop(region);

        // Allocating again after the drop must still work.
        let again = NumaRegion::anon(len, MemPolicy::Local, HugePageMode::None, Prefault::Touch)
            .expect("allocation should succeed");
        assert_eq!(again.len(), len);
    }

    #[test]
    fn test_hard_mode_mbind_failure_returns_error() {
        let policy = MemPolicy::Bind(numaperf_core::NodeMask::new());
        let result = NumaRegion::anon_with_mode(
            4096,
            policy,
            HugePageMode::None,
            Prefault::None,
            HardMode::Strict,
        );
        assert!(result.is_err());
    }

    #[test]
    fn test_region_write_read() {
        let mut region =
            NumaRegion::anon(4096, MemPolicy::Local, HugePageMode::None, Prefault::Touch)
                .expect("allocation should succeed");

        let slice = region.as_mut_slice();
        slice[0] = 42;
        slice[4095] = 99;

        let slice = region.as_slice();
        assert_eq!(slice[0], 42);
        assert_eq!(slice[4095], 99);
    }

    #[test]
    fn test_region_with_policy() {
        let region = NumaRegion::anon(
            4096 * 100,
            MemPolicy::Preferred(NodeId::new(0)),
            HugePageMode::None,
            Prefault::Touch,
        )
        .expect("allocation should succeed");

        assert_eq!(region.policy(), &MemPolicy::Preferred(NodeId::new(0)));
    }

    #[test]
    fn test_region_zero_size() {
        let result = NumaRegion::anon(0, MemPolicy::Local, HugePageMode::None, Prefault::None);

        assert!(result.is_err());
    }

    #[test]
    fn test_region_large() {
        // Allocate 10 MB
        let region = NumaRegion::anon(
            10 * 1024 * 1024,
            MemPolicy::Local,
            HugePageMode::None,
            Prefault::ParallelTouch,
        )
        .expect("allocation should succeed");

        assert_eq!(region.len(), 10 * 1024 * 1024);
    }

    #[test]
    fn test_madvise_failure_downgrades_enforcement() {
        let huge = HugePageMode::TransparentOn;
        let err = || std::io::Error::from_raw_os_error(libc::EINVAL);

        let ok = with_madvise_result(EnforcementLevel::Strict, huge, Ok(()));
        assert!(ok.is_strict());

        let level = with_madvise_result(EnforcementLevel::Strict, huge, Err(err()));
        assert!(level.is_best_effort());
        let reason = level.reason().unwrap();
        assert!(reason.contains("madvise(MADV_HUGEPAGE) failed"));
        assert!(reason.contains(&err().to_string()));

        let level = with_madvise_result(
            EnforcementLevel::none("mbind failed"),
            HugePageMode::TransparentOff,
            Err(err()),
        );
        assert!(level.is_none());
        let reason = level.reason().unwrap();
        assert!(reason.starts_with("mbind failed; madvise(MADV_NOHUGEPAGE) failed"));
    }

    #[test]
    fn test_region_reports_madvise_failure() {
        let huge = HugePageMode::TransparentOn;
        let mut mapping = syscall::mmap_anon(4096, huge).expect("mmap should succeed");
        mapping.madvise_error = Some(std::io::Error::from_raw_os_error(libc::EINVAL));

        let region = NumaRegion::from_mapping(
            mapping,
            4096,
            MemPolicy::Local,
            huge,
            Prefault::None,
            HardMode::Soft,
        )
        .expect("a failed madvise should not fail the allocation");

        assert!(!region.enforcement().is_strict());
        let reason = region.enforcement().reason().unwrap();
        assert!(reason.contains("madvise(MADV_HUGEPAGE) failed"));
    }

    /// Maps 1 MiB with explicit 2 MiB huge pages and checks that it unmaps.
    ///
    /// Requires free 2 MiB huge pages (`vm.nr_hugepages > 0`). To run it:
    ///
    /// ```text
    /// sudo sysctl vm.nr_hugepages=4
    /// cargo test -p numaperf-mem -- --ignored
    /// ```
    ///
    /// If the default huge page size is not 2 MiB, reserve pages with
    /// `echo 4 | sudo tee /sys/kernel/mm/hugepages/hugepages-2048kB/nr_hugepages`.
    #[test]
    #[ignore]
    #[cfg(target_os = "linux")]
    fn test_explicit_2mb_unmaps() {
        let region = NumaRegion::anon(
            1 << 20,
            MemPolicy::Local,
            HugePageMode::Explicit2MB,
            Prefault::Touch,
        )
        .expect("hugetlb mapping should succeed (is vm.nr_hugepages > 0?)");

        assert_eq!(region.len(), 1 << 20);
        assert_eq!(region.mapped_len, 2 << 20);

        // Unmap with the length `Drop` would use, so an error is observed.
        let region = std::mem::ManuallyDrop::new(region);
        syscall::munmap(region.ptr, region.mapped_len).expect("munmap should succeed");
    }
}
