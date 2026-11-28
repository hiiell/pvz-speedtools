//! Minimal x86 DLL injector for `pvz_speedhack.dll`.
//!
//! Usage: `injector.exe [path\to\pvz_speedhack.dll]`
//! Without an argument it looks for `pvz_speedhack.dll` next to itself.

use std::env;
use std::ffi::{c_void, CString};
use std::mem;
use std::path::PathBuf;

use windows::core::PCSTR;
use windows::Win32::Foundation::{CloseHandle, HMODULE};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::Win32::System::Memory::{VirtualAllocEx, MEM_COMMIT, MEM_RESERVE, PAGE_READWRITE};
use windows::Win32::System::Threading::{
    CreateRemoteThread, OpenProcess, PROCESS_CREATE_THREAD, PROCESS_QUERY_INFORMATION,
    PROCESS_VM_OPERATION, PROCESS_VM_READ, PROCESS_VM_WRITE,
};

type LoadLibraryAFn = unsafe extern "system" fn(PCSTR) -> HMODULE;
type ThreadProcFn = unsafe extern "system" fn(*mut c_void) -> u32;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dll_path = match env::args().nth(1) {
        Some(argument) => PathBuf::from(argument),
        None => env::current_exe()?.with_file_name("pvz_speedhack.dll"),
    };
    let dll_path = dll_path.canonicalize()?;
    let dll_bytes = CString::new(dll_path.to_string_lossy().as_bytes())?;
    let bytes = dll_bytes.as_bytes_with_nul();

    let pid = find_target_process().ok_or("popcapgame1.exe / PlantsVsZombies.exe not found")?;
    println!("Found target process: PID {pid}");

    let desired_access = PROCESS_CREATE_THREAD
        | PROCESS_QUERY_INFORMATION
        | PROCESS_VM_OPERATION
        | PROCESS_VM_WRITE
        | PROCESS_VM_READ;
    let process = unsafe { OpenProcess(desired_access, false, pid)? };

    let remote_memory = unsafe {
        VirtualAllocEx(
            process,
            None,
            bytes.len(),
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if remote_memory.is_null() {
        return Err("VirtualAllocEx failed".into());
    }

    let mut written = 0_usize;
    let wrote = unsafe {
        WriteProcessMemory(
            process,
            remote_memory,
            bytes.as_ptr() as *const c_void,
            bytes.len(),
            Some(&mut written),
        )
    };
    if wrote.is_err() || written != bytes.len() {
        return Err("WriteProcessMemory failed".into());
    }

    let kernel32 = unsafe { GetModuleHandleA(PCSTR(b"kernel32.dll\0".as_ptr()))? };
    let load_library = unsafe { proc_address(kernel32, b"LoadLibraryA\0") }
        .ok_or("LoadLibraryA not found in kernel32.dll")?;
    let load_library: LoadLibraryAFn = unsafe { mem::transmute(load_library) };

    let thread = unsafe {
        CreateRemoteThread(
            process,
            None,
            0,
            Some(mem::transmute::<LoadLibraryAFn, ThreadProcFn>(load_library)),
            Some(remote_memory),
            0,
            None,
        )?
    };

    println!("Injected {} (PID {pid})", dll_path.display());
    unsafe {
        let _ = CloseHandle(thread);
        let _ = CloseHandle(process);
    }
    Ok(())
}

unsafe fn proc_address(module: HMODULE, name: &[u8]) -> Option<*const ()> {
    let address = GetProcAddress(module, PCSTR(name.as_ptr()))?;
    Some(address as *const ())
}

fn find_target_process() -> Option<u32> {
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0).ok()?;
        let mut entry = PROCESSENTRY32W {
            dwSize: mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };

        if Process32FirstW(snapshot, &mut entry).is_ok() {
            loop {
                if is_target_exe(&entry.szExeFile) {
                    let _ = CloseHandle(snapshot);
                    return Some(entry.th32ProcessID);
                }
                if Process32NextW(snapshot, &mut entry).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snapshot);
        None
    }
}

fn is_target_exe(exe_name: &[u16]) -> bool {
    let length = exe_name
        .iter()
        .position(|&character| character == 0)
        .unwrap_or(exe_name.len());
    let name = String::from_utf16_lossy(&exe_name[..length]);
    name.eq_ignore_ascii_case("popcapgame1.exe") || name.eq_ignore_ascii_case("PlantsVsZombies.exe")
}
