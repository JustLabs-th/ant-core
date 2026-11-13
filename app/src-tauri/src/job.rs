//! Ends everything the app started when the app ends.
//!
//! Commands, MCP servers and hooks are child processes. Windows does not end
//! children with their parent, so closing the app (or a crash) left them
//! running, e.g. a long `Start-Sleep` or a dev server. The app puts itself in a
//! job object that kills every process in it when its last handle closes, which
//! happens when the app exits; children join the job when they start.

/// The job's handle, kept so an update can loosen it (see [`let_children_outlive_app`]).
#[cfg(windows)]
static JOB: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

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
        JOB.store(job as usize, std::sync::atomic::Ordering::SeqCst);
    }
}

/// Stops the job from killing its processes when the app exits. The updater's
/// installer is started by the app and must keep running after the app closes,
/// or the update is killed halfway and nothing is installed.
#[cfg(windows)]
pub fn let_children_outlive_app() {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::System::JobObjects::{
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation, SetInformationJobObject,
    };
    let job = JOB.load(std::sync::atomic::Ordering::SeqCst);
    if job == 0 {
        return;
    }
    // SAFETY: the handle is the job made above and is never closed while the app runs;
    // a zeroed limit struct clears KILL_ON_JOB_CLOSE.
    unsafe {
        let info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        if SetInformationJobObject(
            job as _,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) == 0
        {
            eprintln!("ant: could not loosen the job object; the update may be stopped when the app exits");
        }
    }
}

#[cfg(not(windows))]
pub fn kill_children_on_exit() {}

#[cfg(not(windows))]
pub fn let_children_outlive_app() {}
