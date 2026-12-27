//! What the tray asks of Windows itself.

use std::os::windows::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::Context as _;
use tauri_winrt_notification::Toast;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
    STGM_READ,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CreateEventW, EVENT_MODIFY_STATE, INFINITE, OpenEventW, SetEvent,
    WaitForSingleObject,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{
    FOLDERID_Programs, IShellLinkW, KF_FLAG_DEFAULT, SHGetKnownFolderPath,
    SetCurrentProcessExplicitAppUserModelID, ShellLink,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, GetSystemMetrics, SM_CXSMICON,
};
use windows::core::{HSTRING, Interface as _, w};

use crate::icon::{self, Behind};

/// The name in the Start menu, and what notifications come from.
const NAME: &str = "qarig";

/// The languages the user lists, the preferred first.
pub fn languages() -> Vec<String> {
    windows::System::UserProfile::GlobalizationPreferences::Languages()
        .map(|list| list.into_iter().map(|tag| tag.to_string_lossy()).collect())
        .unwrap_or_default()
}

/// Whether the taskbar is light or dark.
pub fn taskbar() -> Behind {
    let mut light = 0_u32;
    let mut size = size_of::<u32>() as u32;
    // SAFETY: the value is written into `light`, whose size is given.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("SystemUsesLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut light).cast()),
            Some(&raw mut size),
        )
    };
    if read.is_ok() && light == 1 {
        Behind::Light
    } else {
        Behind::Dark
    }
}

/// How wide an icon in the notification area is.
pub fn icon_size() -> u32 {
    // SAFETY: plain call.
    let size = unsafe { GetSystemMetrics(SM_CXSMICON) };
    u32::try_from(size).unwrap_or_default().clamp(16, 64)
}

/// Opens a web page in the user's browser. Nothing but web pages: the address may come from
/// an agent's text.
pub fn browse(url: &str) {
    let web = url::Url::parse(url).is_ok_and(|url| matches!(url.scheme(), "http" | "https"));
    if !web {
        tracing::warn!("did not open something that is not a web page");
        return;
    }
    let start = |flags| {
        Command::new("rundll32.exe")
            .args(["url.dll,FileProtocolHandler", url])
            .creation_flags(flags)
            .spawn()
    };
    // Outside the launcher's job object, with which the browser would end.
    let started = start(CREATE_BREAKAWAY_FROM_JOB.0).or_else(|_| start(0));
    if let Err(e) = started {
        tracing::warn!("cannot open the browser: {e}");
    }
}

/// What Windows knows this data directory's tray by.
fn app_id(id: &str) -> String {
    format!("{NAME}.{id}")
}

/// Shows a notification; `opened` runs when it is clicked.
pub fn notify(
    id: &str,
    title: &str,
    text: &str,
    opened: impl Fn() + Send + 'static,
) -> anyhow::Result<()> {
    Toast::new(&app_id(id))
        .title(title)
        .text1(text)
        .on_activated(move |_| {
            opened();
            Ok(())
        })
        .show()
        .context("cannot show a notification")
}

/// Puts qarig into the Start menu: people look for programs there, and Windows only shows
/// notifications of a program that has an entry with its id. Done at every start, by this
/// program: it is the one that is certain to run as the user's own.
pub fn register(id: &str, data_dir: &Path, tray_dir: &Path) -> anyhow::Result<()> {
    let icon = tray_dir.join("qarig.ico");
    std::fs::write(&icon, icon::app_file())?;
    let program = std::env::current_exe()?;
    let app = HSTRING::from(app_id(id));
    // SAFETY: COM is initialised for this thread first; every string lives until its call
    // returns.
    unsafe {
        SetCurrentProcessExplicitAppUserModelID(&app)?;
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let entry = entry(data_dir, id)?;
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.SetPath(&HSTRING::from(program.as_os_str()))?;
        link.SetArguments(&HSTRING::from(arguments(data_dir)))?;
        link.SetWorkingDirectory(&HSTRING::from(data_dir.as_os_str()))?;
        link.SetIconLocation(&HSTRING::from(icon.as_os_str()), 0)?;
        let properties: IPropertyStore = link.cast()?;
        properties.SetValue(
            &PKEY_AppUserModel_ID,
            &PROPVARIANT::from(app_id(id).as_str()),
        )?;
        properties.Commit()?;
        let file: IPersistFile = link.cast()?;
        file.Save(&HSTRING::from(entry.as_os_str()), true)?;
    }
    Ok(())
}

/// Removes what [`register`] put into the Start menu.
pub fn unregister(id: &str, data_dir: &Path) -> anyhow::Result<()> {
    // SAFETY: COM is initialised for this thread first.
    let entry = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        entry(data_dir, id)?
    };
    match std::fs::remove_file(&entry) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("cannot remove {}", entry.display()))
        }
        _ => Ok(()),
    }
}

/// The command line of the entry for `data_dir`, by which it is recognised: the program may
/// have moved.
fn arguments(data_dir: &Path) -> String {
    format!("--open \"{}\"", data_dir.display())
}

/// The Start menu's file for `data_dir`: `qarig`, unless that is another data directory's.
///
/// # Safety
///
/// COM is initialised on this thread.
unsafe fn entry(data_dir: &Path, id: &str) -> anyhow::Result<PathBuf> {
    // SAFETY: the returned string is copied; it is a few bytes that live as long as the program.
    let programs = unsafe { SHGetKnownFolderPath(&FOLDERID_Programs, KF_FLAG_DEFAULT, None)? };
    // SAFETY: a valid string from the call above.
    let programs = PathBuf::from(unsafe { programs.to_string()? });
    let plain = programs.join(format!("{NAME}.lnk"));
    // SAFETY: as this function.
    let others = unsafe { read(&plain) }.is_some_and(|(program, given)| {
        program.is_file() && !given.eq_ignore_ascii_case(&arguments(data_dir))
    });
    Ok(if others {
        programs.join(format!("{NAME} ({id}).lnk"))
    } else {
        plain
    })
}

/// What a Start menu entry starts, and with what arguments.
///
/// # Safety
///
/// COM is initialised on this thread.
unsafe fn read(entry: &Path) -> Option<(PathBuf, String)> {
    if !entry.is_file() {
        return None;
    }
    let (mut path, mut arguments) = ([0_u16; 1024], [0_u16; 1024]);
    // SAFETY: the buffers' lengths go with them; the strings live until each call returns.
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(entry.as_os_str()), STGM_READ)
            .ok()?;
        link.GetPath(&mut path, std::ptr::null_mut(), 0).ok()?;
        link.GetArguments(&mut arguments).ok()?;
    }
    let text = |buffer: &[u16]| {
        let length = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        String::from_utf16_lossy(&buffer[..length])
    };
    Some((PathBuf::from(text(&path)), text(&arguments)))
}

/// How a second start tells the running tray to show the board.
pub struct Doorbell(HANDLE);

// SAFETY: a handle of an event may be used from any thread.
unsafe impl Send for Doorbell {}

fn doorbell_name(id: &str) -> HSTRING {
    // In this desktop session only.
    HSTRING::from(format!(r"Local\{NAME}-{id}-open"))
}

impl Doorbell {
    /// This tray's own.
    pub fn new(id: &str) -> anyhow::Result<Self> {
        // SAFETY: the name lives until the call returns.
        let event = unsafe { CreateEventW(None, false, false, &doorbell_name(id))? };
        Ok(Self(event))
    }

    /// Waits until somebody rings. `false` when that is no longer possible.
    pub fn wait(&self) -> bool {
        // SAFETY: the handle is valid as long as `self`.
        unsafe { WaitForSingleObject(self.0, INFINITE) == WAIT_OBJECT_0 }
    }
}

impl Drop for Doorbell {
    fn drop(&mut self) {
        // SAFETY: owned by nothing else.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Rings at the tray `id`. `false` when it does not run.
pub fn ring(id: &str) -> bool {
    // SAFETY: the name lives until the call returns, and the handle is closed once.
    unsafe {
        let Ok(event) = OpenEventW(EVENT_MODIFY_STATE, false, &doorbell_name(id)) else {
            return false;
        };
        // This process was started by the user's click; the one that runs shall come forward.
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let rung = SetEvent(event).is_ok();
        let _ = CloseHandle(event);
        rung
    }
}
