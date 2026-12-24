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
            let bg_modes = dict
                .entry("UIBackgroundModes".into())
                .or_insert_with(|| plist::Value::Array(Vec::new()));
            if let Some(arr) = bg_modes.as_array_mut() {
                let has_audio = arr
                    .iter()
                    .any(|item| item.as_string() == Some("audio"));
                if !has_audio {
                    arr.push(plist::Value::String("audio".to_string()));
                }
            }
        }) {
            println!("cargo:warning=更新 iOS Info.plist 失败: {err}");
        }
    }

    tauri_plugin::Builder::new(COMMANDS)
        .android_path("android")
        .ios_path("ios")
        .build();
}
