//! Keeps the app small.

/// Makes freed memory go back to the system. To be called before any thread
/// starts.
///
/// glibc gives threads memory pools of their own, up to eight for each
/// processor core, and keeps what was freed in them. The models need large
/// pieces for a moment, on threads that come and go, so on a computer with
/// many cores that adds up to a gigabyte nobody uses.
pub fn configure() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: only sets numbers, before there is another thread.
    unsafe {
        const MIB: libc::c_int = 1024 * 1024;
        libc::mallopt(libc::M_ARENA_MAX, 4);
        // Larger pieces are borrowed from the system one by one.
        libc::mallopt(libc::M_MMAP_THRESHOLD, MIB);
        libc::mallopt(libc::M_TRIM_THRESHOLD, 4 * MIB);
    }
}

/// Returns what is free now, for when something large was let go.
pub fn release() {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    // SAFETY: has no preconditions.
    unsafe {
        libc::malloc_trim(0);
    }
}
