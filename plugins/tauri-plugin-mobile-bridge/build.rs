const COMMANDS: &[&str] = &[];

fn main() {
    #[cfg(target_os = "macos")]
    {
        if let Err(err) = tauri_plugin::mobile::update_info_plist(|dict| {
            dict.insert(
                "NSMicrophoneUsageDescription".into(),
                "用于识别周围环境与扬声器播放的音乐，以便实时同步歌词".into(),
            );
            dict.insert(
                "NSAppleMusicUsageDescription".into(),
                "用于读取本机音乐当前播放曲目与进度，辅助实时同步歌词".into(),
            );
            dict.insert(
                "NSLocalNetworkUsageDescription".into(),
                "用于在局域网内发现并与电脑或其他手机互相共享实时歌词".into(),
            );
            dict.insert("NSSupportsLiveActivities".into(), true.into());
            dict.insert("NSSupportsLiveActivitiesFrequentUpdates".into(), true.into());
            let mut modes = dict
                .get("UIBackgroundModes")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if !modes.iter().any(|item| item.as_string() == Some("audio")) {
                modes.push(plist::Value::String("audio".to_string()));
            }
            dict.insert("UIBackgroundModes".into(), plist::Value::Array(modes));
        }) {
            println!("cargo:warning=更新 iOS Info.plist 失败: {err}");
        }
    }

    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .ios_path("ios")
        .build();
}
