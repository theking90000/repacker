use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf, ptr};

use windows_sys::Win32::{
    System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize},
    UI::{
        Input::KeyboardAndMouse::GetActiveWindow,
        Shell::{BROWSEINFOW, SHBrowseForFolderW, SHGetPathFromIDListW},
    },
};

pub fn select(parent: bool) -> Option<PathBuf> {
    let title = if parent {
        tr!("Choisir le dossier parent", "Choose the parent folder")
    } else {
        tr!("Choisir le dossier source", "Choose the source folder")
    };
    let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
    let mut display = [0u16; 260];
    let mut path = [0u16; 260];
    // The shell dialog is modal. The buffers and COM apartment remain valid until it returns.
    let selected = unsafe {
        if CoInitializeEx(ptr::null(), COINIT_APARTMENTTHREADED as u32) < 0 {
            return None;
        }
        let info = BROWSEINFOW {
            hwndOwner: GetActiveWindow(),
            pszDisplayName: display.as_mut_ptr(),
            lpszTitle: title.as_ptr(),
            ulFlags: 0x0001 | 0x0040,
            ..Default::default()
        };
        let item = SHBrowseForFolderW(&info);
        let selected = !item.is_null() && SHGetPathFromIDListW(item, path.as_mut_ptr()) != 0;
        if !item.is_null() {
            CoTaskMemFree(item.cast());
        }
        CoUninitialize();
        selected
    };
    let length = path.iter().position(|value| *value == 0)?;
    selected.then(|| PathBuf::from(OsString::from_wide(&path[..length])))
}
