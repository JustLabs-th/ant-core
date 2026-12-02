//! The operating system calls. All the `unsafe` in the crate is here.
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::path::Path;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::Isolation::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Console::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

use crate::SandboxMode;

/// One AppContainer profile for every command ant runs; folders are granted to its identity.
const PROFILE: &str = "ant.code.sandbox";

/// The integrity level "Low".
const LOW_INTEGRITY_SID: &str = "S-1-16-4096";
/// `SE_GROUP_INTEGRITY`: the attribute that marks a label in a token.
const SE_GROUP_INTEGRITY_ATTRIBUTE: u32 = 0x0000_0020;
/// `PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES`: the attribute that puts a new process in an AppContainer.
const ATTRIBUTE_SECURITY_CAPABILITIES: usize = 0x0002_0009;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

fn os_error(what: &str) -> String {
    // SAFETY: reads the calling thread's last error code.
    let code = unsafe { GetLastError() };
    format!("{what} failed (Windows error {code})")
}

/// Runs the command in the sandbox and returns its exit code, or [`crate::LAUNCH_FAILED`] when it could not start.
pub(crate) fn launch(mode: SandboxMode, cwd: &Path, program: &str, args: &[String]) -> i32 {
    match run(mode, cwd, program, args) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("ant sandbox: {e}");
            crate::LAUNCH_FAILED
        }
    }
}

fn run(mode: SandboxMode, cwd: &Path, program: &str, args: &[String]) -> Result<i32, String> {
    let mut command_line = wide(&crate::command_line(program, args));
    let cwd = wide(&cwd.to_string_lossy());
    let job = make_job()?;
    let std = std_handles();
    let process = match mode {
        SandboxMode::Low => spawn_low(&mut command_line, &cwd, std)?,
        SandboxMode::AppContainer => spawn_appcontainer(&mut command_line, &cwd, std)?,
        SandboxMode::Off => return Err("a command was asked to run in a sandbox that is off".to_owned()),
    };
    // SAFETY: `process` holds the handles `CreateProcess*` returned; the process is still suspended.
    unsafe {
        // In the job before it runs, so it cannot outlive this program: the job ends everything in it when
        // this program ends, however it ends.
        if AssignProcessToJobObject(job, process.hProcess) == 0 {
            let error = os_error("putting the command in a job");
            TerminateProcess(process.hProcess, 1);
            return Err(error);
        }
        ResumeThread(process.hThread);
        WaitForSingleObject(process.hProcess, INFINITE);
        let mut code = 0u32;
        GetExitCodeProcess(process.hProcess, &mut code);
        CloseHandle(process.hThread);
        CloseHandle(process.hProcess);
        // The job handle is closed when this program exits, which ends anything the command left running.
        Ok(code as i32)
    }
}

/// A job that ends every process in it when its last handle closes.
fn make_job() -> Result<HANDLE, String> {
    // SAFETY: plain calls with a zeroed, fully initialised limit structure.
    unsafe {
        let job = CreateJobObjectW(null(), null());
        if job.is_null() {
            return Err(os_error("creating a job"));
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32;
        if SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&raw const info).cast::<c_void>(), size) == 0 {
            return Err(os_error("limiting the job"));
        }
        Ok(job)
    }
}

/// This program's standard input, output and error, made inheritable so the command gets the same pipes.
fn std_handles() -> (HANDLE, HANDLE, HANDLE) {
    // SAFETY: only reads the process's standard handles and sets an inherit flag on them.
    unsafe {
        let handles = (GetStdHandle(STD_INPUT_HANDLE), GetStdHandle(STD_OUTPUT_HANDLE), GetStdHandle(STD_ERROR_HANDLE));
        for handle in [handles.0, handles.1, handles.2] {
            if !handle.is_null() && handle != INVALID_HANDLE_VALUE {
                SetHandleInformation(handle, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
            }
        }
        handles
    }
}

fn startup_info(std: (HANDLE, HANDLE, HANDLE)) -> STARTUPINFOW {
    // SAFETY: an all-zero STARTUPINFOW is a valid empty value; the size and handles are then set.
    let mut info: STARTUPINFOW = unsafe { zeroed() };
    info.cb = size_of::<STARTUPINFOW>() as u32;
    info.dwFlags = STARTF_USESTDHANDLES;
    (info.hStdInput, info.hStdOutput, info.hStdError) = std;
    info
}

/// A process that exists but has not run yet, so it can be put in the job first. No console window.
const START_SUSPENDED_QUIETLY: u32 = CREATE_SUSPENDED | CREATE_NO_WINDOW;

/// Low integrity: the user's own token, without its privileges, labelled Low. It cannot write to what is not
/// labelled Low, but it can read and use the network.
fn spawn_low(command_line: &mut [u16], cwd: &[u16], std: (HANDLE, HANDLE, HANDLE)) -> Result<PROCESS_INFORMATION, String> {
    // SAFETY: every pointer passed lives through its call; handles are closed before returning.
    unsafe {
        let mut current: HANDLE = null_mut();
        let access = TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT;
        if OpenProcessToken(GetCurrentProcess(), access, &mut current) == 0 {
            return Err(os_error("opening this program's token"));
        }
        let mut restricted: HANDLE = null_mut();
        let made = CreateRestrictedToken(current, DISABLE_MAX_PRIVILEGE, 0, null(), 0, null(), 0, null(), &mut restricted);
        CloseHandle(current);
        if made == 0 {
            return Err(os_error("restricting the token"));
        }
        let mut sid: PSID = null_mut();
        if ConvertStringSidToSidW(wide(LOW_INTEGRITY_SID).as_ptr(), &mut sid) == 0 {
            CloseHandle(restricted);
            return Err(os_error("reading the Low integrity identity"));
        }
        let label = TOKEN_MANDATORY_LABEL { Label: SID_AND_ATTRIBUTES { Sid: sid, Attributes: SE_GROUP_INTEGRITY_ATTRIBUTE } };
        let size = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(sid);
        let labelled = SetTokenInformation(restricted, TokenIntegrityLevel, (&raw const label).cast::<c_void>(), size);
        LocalFree(sid.cast());
        if labelled == 0 {
            CloseHandle(restricted);
            return Err(os_error("labelling the token Low"));
        }
        let startup = startup_info(std);
        let mut process: PROCESS_INFORMATION = zeroed();
        let created = CreateProcessAsUserW(
            restricted,
            null(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            START_SUSPENDED_QUIETLY,
            null(),
            cwd.as_ptr(),
            &startup,
            &mut process,
        );
        let error = (created == 0).then(|| os_error("starting the command at Low integrity"));
        CloseHandle(restricted);
        error.map_or(Ok(process), Err)
    }
}

/// An AppContainer: its own identity, which can touch only what was granted to it, with no network.
fn spawn_appcontainer(command_line: &mut [u16], cwd: &[u16], std: (HANDLE, HANDLE, HANDLE)) -> Result<PROCESS_INFORMATION, String> {
    let sid = appcontainer_sid()?;
    // SAFETY: the attribute list buffer and the capabilities outlive the `CreateProcessW` call that reads them.
    unsafe {
        let capabilities = SECURITY_CAPABILITIES { AppContainerSid: sid, Capabilities: null_mut(), CapabilityCount: 0, Reserved: 0 };
        let mut size = 0usize;
        InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
        let mut buffer = vec![0u8; size];
        let list: LPPROC_THREAD_ATTRIBUTE_LIST = buffer.as_mut_ptr().cast();
        if InitializeProcThreadAttributeList(list, 1, 0, &mut size) == 0 {
            return Err(os_error("preparing the process attributes"));
        }
        let set = UpdateProcThreadAttribute(
            list,
            0,
            ATTRIBUTE_SECURITY_CAPABILITIES,
            (&raw const capabilities).cast::<c_void>(),
            size_of::<SECURITY_CAPABILITIES>(),
            null_mut(),
            null(),
        );
        if set == 0 {
            let error = os_error("setting the AppContainer");
            DeleteProcThreadAttributeList(list);
            return Err(error);
        }
        let mut startup: STARTUPINFOEXW = zeroed();
        startup.StartupInfo = startup_info(std);
        startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        startup.lpAttributeList = list;
        let mut process: PROCESS_INFORMATION = zeroed();
        let created = CreateProcessW(
            null(),
            command_line.as_mut_ptr(),
            null(),
            null(),
            1,
            START_SUSPENDED_QUIETLY | EXTENDED_STARTUPINFO_PRESENT,
            null(),
            cwd.as_ptr(),
            &startup.StartupInfo,
            &mut process,
        );
        let error = (created == 0).then(|| os_error("starting the command in the AppContainer"));
        DeleteProcThreadAttributeList(list);
        error.map_or(Ok(process), Err)
    }
}

/// The identity of the AppContainer, created the first time.
fn appcontainer_sid() -> Result<PSID, String> {
    let name = wide(PROFILE);
    let mut sid: PSID = null_mut();
    // SAFETY: `name` is a NUL-terminated string that lives through both calls.
    unsafe {
        let created = CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid);
        if created != 0 {
            // It exists already (or could not be created): ask for the identity of the existing one.
            let derived = DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid);
            if derived != 0 {
                return Err(format!("the AppContainer could not be created ({created:#x}) or found ({derived:#x})"));
            }
        }
    }
    Ok(sid)
}

/// The AppContainer's identity as text (`S-1-15-2-...`), to grant it access to a folder.
pub(crate) fn appcontainer_sid_string() -> Result<String, String> {
    let sid = appcontainer_sid()?;
    // SAFETY: the returned string is NUL-terminated and freed with `LocalFree` after it is copied.
    unsafe {
        let mut text: *mut u16 = null_mut();
        if ConvertSidToStringSidW(sid, &mut text) == 0 {
            return Err(os_error("reading the AppContainer identity"));
        }
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        let sid_text = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
        LocalFree(text.cast());
        Ok(sid_text)
    }
}
