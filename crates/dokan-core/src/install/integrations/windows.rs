//! Narrow COM boundary for creating ordinary Unicode shell-link files.
use std::path::Path;

use windows::{
    Win32::{
        System::Com::{
            CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
            CoUninitialize, IPersistFile,
        },
        UI::Shell::{IShellLinkW, ShellLink},
    },
    core::{HSTRING, Interface},
};

/// Initialize COM on this thread and save a link into the private generation before publication.
pub(super) fn create(
    path: &Path,
    target: &Path,
    arguments: &str,
    icon: Option<&Path>,
) -> Result<(), super::StateError> {
    // SAFETY: COM interfaces stay on this thread and all UTF-16 buffers outlive each synchronous call.
    unsafe {
        let initialized = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        if initialized.is_err() && initialized != windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            return Err(super::StateError::ShellLink {
                source: initialized.into(),
            });
        }
        let result = (|| -> windows::core::Result<()> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(dunce::simplified(target)))?;
            if let Some(parent) = target.parent() {
                link.SetWorkingDirectory(&HSTRING::from(dunce::simplified(parent)))?;
            }
            link.SetArguments(&HSTRING::from(arguments))?;
            if let Some(icon) = icon {
                link.SetIconLocation(&HSTRING::from(dunce::simplified(icon)), 0)?;
            }
            let file: IPersistFile = link.cast()?;
            file.Save(&HSTRING::from(path), true)
        })();
        if initialized.is_ok() {
            CoUninitialize();
        }
        result.map_err(|source| super::StateError::ShellLink { source })
    }
}
