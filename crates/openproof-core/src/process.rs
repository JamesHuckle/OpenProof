//! Makes sure a model server never outlives OpenProof.

use std::process::Child;

/// Ties `child` to this process: when OpenProof exits or crashes, Windows
/// closes the job and terminates the model server with it.
#[cfg(windows)]
pub fn kill_with_parent(child: &Child) {
    use std::os::windows::io::AsRawHandle;
    use std::sync::OnceLock;
    use windows_sys::Win32::System::JobObjects::*;

    struct Job(isize);
    static JOB: OnceLock<Job> = OnceLock::new();
    let job = JOB.get_or_init(|| unsafe {
        let h = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if !h.is_null() {
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                h,
                JobObjectExtendedLimitInformation,
                &info as *const _ as *const _,
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            );
        }
        Job(h as isize)
    });
    if job.0 != 0 {
        unsafe {
            AssignProcessToJobObject(job.0 as _, child.as_raw_handle() as _);
        }
    }
}

#[cfg(not(windows))]
pub fn kill_with_parent(_child: &Child) {}
