//! Windows 开机自动启动（HKCU Run 注册表项）。

#[cfg(windows)]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APP_VALUE: &str = "OKayLyric";

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(RUN_SUBKEY)
        .map_err(|e| format!("打开开机启动注册表项失败: {e}"))?;

    if enabled {
        let exe = std::env::current_exe().map_err(|e| format!("读取程序路径失败: {e}"))?;
        let quoted = format!("\"{}\"", exe.display());
        key.set_value(APP_VALUE, &quoted)
            .map_err(|e| format!("写入开机启动项失败: {e}"))?;
    } else {
        let _ = key.delete_value(APP_VALUE);
    }
    Ok(())
}

#[cfg(windows)]
pub fn is_autostart_enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
    const APP_VALUE: &str = "OKayLyric";

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    hkcu.open_subkey(RUN_SUBKEY)
        .ok()
        .and_then(|k| k.get_value::<String, _>(APP_VALUE).ok())
        .is_some_and(|v| !v.trim().is_empty())
}

#[cfg(not(windows))]
pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let _ = enabled;
    Ok(())
}

#[cfg(not(windows))]
pub fn is_autostart_enabled() -> bool {
    false
}
