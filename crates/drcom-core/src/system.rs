//! Small frontend-independent platform facts.

/// Native host name even for GUI launches whose environment lacks HOSTNAME.
pub fn host_name() -> String {
    for name in ["COMPUTERNAME", "HOSTNAME"] {
        if let Ok(value) = std::env::var(name)
            && !value.trim().is_empty()
        {
            return value;
        }
    }
    #[cfg(unix)]
    {
        let mut buffer = [0u8; 256];
        if unsafe { libc::gethostname(buffer.as_mut_ptr().cast(), buffer.len()) } == 0 {
            let length = buffer
                .iter()
                .position(|byte| *byte == 0)
                .unwrap_or(buffer.len());
            if let Ok(value) = std::str::from_utf8(&buffer[..length])
                && !value.trim().is_empty()
            {
                return value.to_string();
            }
        }
    }
    "DRCOM-PC".into()
}

/// Runs a PowerShell script in an elevated (UAC) hidden PowerShell process via
/// UTF-16LE Base64 `-EncodedCommand`, avoiding any shell-argument quoting.
#[cfg(windows)]
pub(crate) fn run_elevated_powershell(script: &str) -> Result<Option<i32>, String> {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use std::os::windows::process::CommandExt;

    let encoded = STANDARD.encode(
        script
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>(),
    );
    // Only fixed switches and a base64 payload reach the outer command.
    // Windows displays the standard UAC dialog at this point.
    let wrapper = format!(
        r#"try {{ $p = Start-Process -FilePath "$env:SystemRoot\System32\WindowsPowerShell\v1.0\powershell.exe" -Verb RunAs -WindowStyle Hidden -ArgumentList '-NoProfile -NonInteractive -WindowStyle Hidden -EncodedCommand {encoded}' -Wait -PassThru; exit $p.ExitCode }} catch {{ exit 12 }}"#
    );
    let output = std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-Command", &wrapper])
        .creation_flags(0x08000000)
        .output()
        .map_err(|e| e.to_string())?;
    Ok(output.status.code())
}
