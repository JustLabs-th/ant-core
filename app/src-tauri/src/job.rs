//! Ends everything the app started when the app ends.
//!
//! Commands, MCP servers and hooks are child processes. Windows does not end
//! children with their parent, so closing the app (or a crash) left them
//! running, e.g. a long `Start-Sleep` or a dev server. The app puts itself in a
//! job object that kills every process in it when its last handle closes, which
//! happens when the app exits; children join the job when they start.

#[cfg(windows)]
pub fn kill_children_on_exit() {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: plain Win32 calls with a zeroed, correctly sized struct. The job
    // handle is deliberately never closed: Windows closes it when the process
    // exits, and that is what ends the children.
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            eprintln!("ant: could not create a job object; child processes may outlive the app");
            return;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        );
        if set == 0 || AssignProcessToJobObject(job, GetCurrentProcess()) == 0 {
            eprintln!("ant: could not join the job object; child processes may outlive the app");
        }
    }
}

#[cfg(not(windows))]
pub fn kill_children_on_exit() {}
