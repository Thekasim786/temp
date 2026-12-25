//! A desktop without windows for commands: on the user's, a program could look at the
//! screen, send keys to the user's windows and read the clipboard.

use std::ptr::{null, null_mut};

use windows_sys::Win32::System::StationsAndDesktops::{
    CloseDesktop, CloseWindowStation, CreateDesktopW, CreateWindowStationW,
    GetUserObjectInformationW, HDESK, HWINSTA, SetProcessWindowStation, UOI_NAME,
};

use super::sys::{last_error, wide};

const GENERIC_ALL: u32 = 0x1000_0000;
const DESKTOP: &str = "knurl";

pub struct Desktop {
    station: HWINSTA,
    desktop: HDESK,
}

impl Desktop {
    /// Makes one, and a window station around it, for the session of the sandbox account.
    /// For the helper only, which has no use for the station it was started on: the process
    /// moves to the new one.
    pub fn new() -> Result<Self, u32> {
        // SAFETY: names end with zeros. What was made is closed on drop.
        unsafe {
            // Only administrators may choose the name; Windows takes that of the session.
            let station = CreateWindowStationW(null(), 0, GENERIC_ALL, null());
            if station.is_null() {
                return Err(last_error());
            }
            let mut made = Self {
                station,
                desktop: null_mut(),
            };
            if SetProcessWindowStation(station) == 0 {
                return Err(last_error());
            }
            let name = wide(DESKTOP);
            made.desktop = CreateDesktopW(name.as_ptr(), null(), null(), 0, GENERIC_ALL, null());
            if made.desktop.is_null() {
                return Err(last_error());
            }
            Ok(made)
        }
    }

    /// `station\desktop`, as programs are started on it.
    pub fn name(&self) -> Result<String, u32> {
        let mut name = [0u16; 128];
        let mut len = 0;
        // SAFETY: the length is that of the buffer, in bytes.
        let ok = unsafe {
            GetUserObjectInformationW(
                self.station,
                UOI_NAME,
                name.as_mut_ptr().cast(),
                size_of_val(&name) as u32,
                &mut len,
            )
        };
        if ok == 0 {
            return Err(last_error());
        }
        let end = name.iter().position(|c| *c == 0).unwrap_or(name.len());
        let station = String::from_utf16_lossy(&name[..end]);
        Ok(format!("{station}\\{DESKTOP}"))
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        // SAFETY: made by `new`, closed once. A station still in use stays until it is not.
        unsafe {
            if !self.desktop.is_null() {
                CloseDesktop(self.desktop);
            }
            CloseWindowStation(self.station);
        }
    }
}
