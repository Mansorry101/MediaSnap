use anyhow::{Context, Result};
use std::path::PathBuf;
use std::process::Command;

pub fn handle_uri(uri: &str) -> Result<()> {
    let parsed_path = uri
        .split("path=")
        .nth(1)
        .map(|s| s.split('&').next().unwrap_or(s))
        .map(percent_decode)
        .context("Missing path parameter")?;

    reveal_path(&parsed_path)
}

pub fn reveal_path(path: &str) -> Result<()> {
    #[cfg(windows)]
    {
        let target = PathBuf::from(path);
        if target.exists() {
            Command::new("explorer.exe")
                .arg(format!("/select,{}", path))
                .spawn()?;
        } else if let Some(parent) = target.parent() {
            if parent.exists() {
                Command::new("explorer.exe").arg(parent).spawn()?;
            }
        }
    }
    #[cfg(target_os = "macos")]
    {
        let target = PathBuf::from(path);
        if target.exists() {
            Command::new("open").args(["-R", path]).spawn()?;
        } else if let Some(parent) = target.parent() {
            if parent.exists() {
                Command::new("open").arg(parent).spawn()?;
            }
        }
    }
    Ok(())
}

pub fn open_in_default_app(path: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("cmd")
            .args(["/C", "start", "", path])
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()?;
    }
    #[cfg(target_os = "macos")]
    {
        Command::new("open").arg(path).spawn()?;
    }
    Ok(())
}

pub fn is_registered() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("reg")
            .args(["query", r"HKCU\Software\Classes\mediasnap\shell\open\command"])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false)
    }
    #[cfg(target_os = "macos")]
    {
        // Registered automatically by Info.plist CFBundleURLTypes inside MediaSnap.app
        true
    }
    #[cfg(not(any(windows, target_os = "macos")))]
    {
        false
    }
}

#[allow(unused_variables)]
pub fn set_registered(enable: bool) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        if enable {
            let exe = std::env::current_exe().context("cannot resolve current executable")?;
            let exe_str = exe.to_string_lossy().to_string();
            let cmd_val = format!("\"{}\" --uri \"%1\"", exe_str);

            let run_reg = |args: &[&str]| -> Result<()> {
                let st = Command::new("reg")
                    .args(args)
                    .creation_flags(CREATE_NO_WINDOW)
                    .status()?;
                if !st.success() {
                    anyhow::bail!("reg.exe failed for {:?}", args);
                }
                Ok(())
            };

            run_reg(&[
                "add",
                r"HKCU\Software\Classes\mediasnap",
                "/ve",
                "/d",
                "URL:MediaSnap File Protocol",
                "/f",
            ])?;
            run_reg(&[
                "add",
                r"HKCU\Software\Classes\mediasnap",
                "/v",
                "URL Protocol",
                "/d",
                "",
                "/f",
            ])?;
            run_reg(&[
                "add",
                r"HKCU\Software\Classes\mediasnap\shell\open\command",
                "/ve",
                "/d",
                &cmd_val,
                "/f",
            ])?;
        } else {
            let _ = Command::new("reg")
                .args(["delete", r"HKCU\Software\Classes\mediasnap", "/f"])
                .creation_flags(CREATE_NO_WINDOW)
                .status();
        }
    }
    Ok(())
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}
