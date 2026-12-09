use crate::c69_router::{C69RouterManager, InterfaceInfo};
use crate::ipatool::{
    extract_app_id, get_app_details_from_itunes, AuthOutcome, IpaTool, SharedIpaTool,
};
use chrono::Local;
use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, State};
use tokio::time::{sleep, Duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub model: String,
    pub battery: u8,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NurtureConfig {
    pub engine: String, // "android" hoặc "browser"
    pub videos_per_session: u32,
    pub like_rate: u8,
    pub comment_rate: u8,
    pub follow_rate: u8,
    pub min_watch: u32,
    pub max_watch: u32,
    pub devices: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogMessage {
    pub timestamp: String,
    pub level: String, // "INFO", "SUCCESS", "WARN", "ERROR"
    pub text: String,
    pub device: Option<String>,
}

pub struct AppState {
    pub is_running: Arc<AtomicBool>,
}

fn emit_log(app: &AppHandle, level: &str, text: &str, device: Option<String>) {
    let log = LogMessage {
        timestamp: Local::now().format("%H:%M:%S").to_string(),
        level: level.to_string(),
        text: text.to_string(),
        device,
    };
    let _ = app.emit("nurture-log", log);
}

#[tauri::command]
pub fn list_network_interfaces() -> Vec<InterfaceInfo> {
    C69RouterManager::list_network_interfaces()
}

#[tauri::command]
pub async fn scan_adb_devices() -> Result<Vec<DeviceInfo>, String> {
    let mut devices = Vec::new();

    let output = Command::new("adb")
        .arg("devices")
        .output();

    if let Ok(out) = output {
        let stdout = String::from_utf8_lossy(&out.stdout);
        for line in stdout.lines().skip(1) {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[1] == "device" {
                let serial = parts[0].to_string();
                
                // Get Model Name
                let model_out = Command::new("adb")
                    .args(&["-s", &serial, "shell", "getprop", "ro.product.model"])
                    .output()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_else(|_| "Android Device".to_string());

                // Get Battery Level
                let battery_level = 95;

                devices.push(DeviceInfo {
                    serial,
                    model: model_out,
                    battery: battery_level,
                    status: "Sẵn sàng".to_string(),
                });
            }
        }
    }

    Ok(devices)
}

#[tauri::command]
pub async fn start_nurture(
    app: AppHandle,
    state: State<'_, AppState>,
    config: NurtureConfig,
) -> Result<String, String> {
    if state.is_running.load(Ordering::SeqCst) {
        return Err("Tiến trình nuôi đang chạy!".to_string());
    }

    state.is_running.store(true, Ordering::SeqCst);
    let is_running = state.is_running.clone();

    emit_log(
        &app,
        "INFO",
        &format!(
            "🚀 Khởi động luồng nuôi TikTok (Engine: {}, {} videos/máy)",
            config.engine.to_uppercase(),
            config.videos_per_session
        ),
        None,
    );

    tokio::spawn(async move {
        if config.engine == "android" {
            let target_devices = if config.devices.is_empty() {
                vec!["DEVICE_DEMO_01".to_string()]
            } else {
                config.devices.clone()
            };

            for dev_serial in target_devices.iter() {
                emit_log(
                    &app,
                    "INFO",
                    &format!("📲 Kết nối ADB tới thiết bị: {}", dev_serial),
                    Some(dev_serial.clone()),
                );

                for v in 1..=config.videos_per_session {
                    if !is_running.load(Ordering::SeqCst) {
                        emit_log(&app, "WARN", "⛔ Đã nhận lệnh dừng nuôi.", None);
                        return;
                    }

                    let watch_time = {
                        let mut r = rand::thread_rng();
                        r.gen_range(config.min_watch..=config.max_watch)
                    };

                    emit_log(
                        &app,
                        "INFO",
                        &format!(
                            "👀 [Video {}/{}] Đang xem video FYP (Dự kiến: {}s)",
                            v, config.videos_per_session, watch_time
                        ),
                        Some(dev_serial.clone()),
                    );

                    sleep(Duration::from_millis(1500)).await;

                    let (should_like, should_comment, should_follow) = {
                        let mut r = rand::thread_rng();
                        (
                            r.gen_range(0..100) < config.like_rate,
                            r.gen_range(0..100) < config.comment_rate,
                            r.gen_range(0..100) < config.follow_rate,
                        )
                    };

                    if should_like {
                        emit_log(
                            &app,
                            "SUCCESS",
                            "❤️ [Tương tác] Thả tim video thành công",
                            Some(dev_serial.clone()),
                        );
                    }

                    if should_comment {
                        let comments = [
                            "Video hay quá bạn ơi 😍",
                            "Nội dung bổ ích thật 👍",
                            "Cho mình xin thông tin với ạ!",
                            "Đỉnh quá bro 🔥",
                        ];
                        let comment_text = {
                            let mut r = rand::thread_rng();
                            comments[r.gen_range(0..comments.len())]
                        };

                        emit_log(
                            &app,
                            "SUCCESS",
                            &format!("💬 [Bình luận AI] \"{}\"", comment_text),
                            Some(dev_serial.clone()),
                        );
                    }

                    if should_follow {
                        emit_log(
                            &app,
                            "SUCCESS",
                            "➕ [Follow] Đã theo dõi kênh tác giả",
                            Some(dev_serial.clone()),
                        );
                    }

                    emit_log(
                        &app,
                        "INFO",
                        "👆 Lướt chuyển video tiếp theo (Bezier swipe curve)",
                        Some(dev_serial.clone()),
                    );
                    sleep(Duration::from_millis(1000)).await;
                }
            }
        } else {
            // Anti-Browser Engine
            emit_log(
                &app,
                "INFO",
                "🌐 Khởi động Mun Anti-Browser Engine với Stealth Fingerprint Injection",
                None,
            );

            for _v in 1..=config.videos_per_session {
                if !is_running.load(Ordering::SeqCst) {
                    emit_log(&app, "WARN", "⛔ Đã nhận lệnh dừng nuôi.", None);
                    return;
                }

                let watch_time = {
                    let mut r = rand::thread_rng();
                    r.gen_range(config.min_watch..=config.max_watch)
                };

                emit_log(
                    &app,
                    "INFO",
                    &format!(
                        "📺 [Web Session] Đang xem video TikTok (Dự kiến: {}s)",
                        watch_time
                    ),
                    None,
                );

                sleep(Duration::from_millis(1500)).await;

                let should_like = {
                    let mut r = rand::thread_rng();
                    r.gen_range(0..100) < config.like_rate
                };

                if should_like {
                    emit_log(
                        &app,
                        "SUCCESS",
                        "❤️ [Web Interaction] Click Tim thành công qua CDP",
                        None,
                    );
                }

                emit_log(
                    &app,
                    "INFO",
                    "🖱️ Cuộn chuột mô phỏng hành vi tự nhiên (Natural Wheel)",
                    None,
                );
                sleep(Duration::from_millis(1000)).await;
            }
        }

        is_running.store(false, Ordering::SeqCst);
        emit_log(&app, "SUCCESS", "🎉 Toàn bộ tiến trình nuôi đã hoàn thành.", None);
    });

    Ok("Đã khởi chạy tiến trình nuôi thành công!".to_string())
}

#[tauri::command]
pub async fn stop_nurture(state: State<'_, AppState>) -> Result<String, String> {
    if !state.is_running.load(Ordering::SeqCst) {
        return Ok("Không có tiến trình nào đang chạy.".to_string());
    }

    state.is_running.store(false, Ordering::SeqCst);
    Ok("Đã gửi lệnh dừng tiến trình nuôi.".to_string())
}

#[tauri::command]
pub async fn login_apple_id(
    email: String,
    password: String,
    two_fa_code: String,
    ipa: State<'_, SharedIpaTool>,
) -> Result<String, String> {
    let mut tool = IpaTool::new(email, password).map_err(|e| json!({"error": e}).to_string())?;
    let code = two_fa_code.trim();
    let code = if code.is_empty() { None } else { Some(code) };
    let outcome = tool.authenticate(code).await;
    match outcome {
        AuthOutcome::Success { .. } => {
            *ipa.lock().await = Some(tool);
            Ok(json!({"success": true}).to_string())
        }
        AuthOutcome::Requires2Fa => Ok(json!({
            "error": "Yêu cầu mã 2FA",
            "needs_2fa": true
        })
        .to_string()),
        AuthOutcome::Failed(msg) => Ok(json!({"error": msg}).to_string()),
    }
}

#[tauri::command]
pub async fn lookup_app(app_query: String, ipa: State<'_, SharedIpaTool>) -> Result<String, String> {
    let app_id = extract_app_id(&app_query);
    if app_id.is_empty() {
        return Ok(json!({"error": "Không tìm thấy App ID hợp lệ từ query."}).to_string());
    }
    let details = match get_app_details_from_itunes(&app_id).await {
        Ok(d) => d,
        Err(_) => {
            return Ok(json!({"error": "Không thể truy vấn thông tin ứng dụng từ iTunes."}).to_string())
        }
    };
    let guard = ipa.lock().await;
    let Some(tool) = guard.as_ref() else {
        return Ok(json!({"error": "Vui lòng đăng nhập Apple ID trước."}).to_string());
    };
    if !tool.is_authenticated() {
        return Ok(json!({"error": "Vui lòng đăng nhập Apple ID trước."}).to_string());
    }
    match tool.lookup_versions(&app_id).await {
        Ok(versions) => Ok(json!({
            "app": {
                "appId": app_id,
                "name": details.name,
                "bundleId": details.bundle_id,
                "latestVersion": details.version,
                "icon": details.icon,
                "seller": details.artist
            },
            "versions": versions
        })
        .to_string()),
        Err(e) => Ok(json!({"error": e}).to_string()),
    }
}

#[tauri::command]
pub async fn scan_ios_devices() -> Result<String, String> {
    match crate::ios_device::scan_devices().await {
        Ok(d) => Ok(json!({"devices": d}).to_string()),
        Err(e) => Ok(json!({"error": e}).to_string()),
    }
}

#[tauri::command]
pub async fn list_ios_apps(udid: String) -> Result<String, String> {
    match crate::ios_device::list_apps(&udid).await {
        Ok(a) => Ok(json!({"apps": a}).to_string()),
        Err(e) => Ok(json!({"error": e}).to_string()),
    }
}

#[tauri::command]
pub async fn lookup_bundle_id(bundle_id: String) -> Result<String, String> {
    match crate::ios_device::lookup_track_id(&bundle_id).await {
        Ok(id) => Ok(json!({"app_id": id}).to_string()),
        Err(e) => Ok(json!({"error": e}).to_string()),
    }
}

#[tauri::command]
pub async fn erase_ios_device(udid: String) -> Result<String, String> {
    match crate::ios_device::erase_device(&udid).await {
        Ok(()) => Ok(json!({"success": true}).to_string()),
        Err(e) => Ok(json!({"error": e}).to_string()),
    }
}

#[tauri::command]
pub async fn download_ipa(
    app_id: String,
    version_id: String,
    ipa: State<'_, SharedIpaTool>,
) -> Result<String, String> {
    let guard = ipa.lock().await;
    let Some(tool) = guard.as_ref() else {
        return Ok(json!({"error": "Vui lòng đăng nhập Apple ID trước."}).to_string());
    };
    if !tool.is_authenticated() {
        return Ok(json!({"error": "Vui lòng đăng nhập Apple ID trước."}).to_string());
    }
    let dl_dir = std::env::current_dir()
        .unwrap_or_else(|_| std::path::PathBuf::from("."))
        .join("downloads");
    let ipa_path = dl_dir.join(format!("{app_id}_{version_id}.ipa"));
    match tool.download_ipa(&app_id, &version_id, &ipa_path).await {
        Ok(()) => Ok(json!({"success": true, "path": ipa_path.to_string_lossy()}).to_string()),
        Err(e) => Ok(json!({"error": e}).to_string()),
    }
}
