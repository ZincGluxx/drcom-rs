//! Cross-platform IPv6 toggle for the active campus physical adapter.
//!
//! Default-OFF in application preferences; applied only on explicit user action.

/// Whether this platform supports toggling IPv6 in-app.
pub fn is_supported() -> bool {
    unsupported_reason().is_none()
}

/// Human-readable reason when the current platform cannot toggle IPv6 in-app.
pub fn unsupported_reason() -> Option<&'static str> {
    #[cfg(windows)]
    {
        None
    }
    #[cfg(target_os = "linux")]
    {
        crate::static_ipv4::network_manager::unavailable_reason()
    }
    #[cfg(target_os = "macos")]
    {
        crate::static_ipv4::macos::unavailable_reason()
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        Some("当前平台不支持应用内 IPv6 开关；请在系统网络设置中调整")
    }
}

/// Apply an explicit IPv6 toggle to the captured physical adapter.
pub fn apply_to_adapter(
    adapter: &crate::adapter::AdapterInfo,
    disable: bool,
) -> Result<(), String> {
    crate::network_recovery::toggle_ipv6(adapter, disable)
}

/// Enables or disables IPv6 on `adapter_name` using native platform elevation.
pub fn apply(adapter_name: &str, disable: bool) -> Result<(), String> {
    let card = crate::adapter::named_physical_adapter(adapter_name)?;
    apply_to_adapter(&card, disable)
}
