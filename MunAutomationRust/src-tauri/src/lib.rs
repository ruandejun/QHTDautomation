pub mod android_nurture;
pub mod anti_browser;
pub mod c69_router;
pub mod commands;
pub mod ios_device;
pub mod ipatool;
pub mod network_auditor;

use commands::{
    download_ipa, erase_ios_device, list_ios_apps, list_network_interfaces, login_apple_id,
    lookup_app, lookup_bundle_id, scan_adb_devices, scan_ios_devices, start_nurture, stop_nurture, AppState,
};
use ipatool::SharedIpaTool;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use tokio::sync::Mutex;

pub fn run() {
    tauri::Builder::default()
        .plugin(tauri_plugin_opener::init())
        .manage(AppState {
            is_running: Arc::new(AtomicBool::new(false)),
        })
        .manage(Arc::new(Mutex::new(None::<ipatool::IpaTool>)) as SharedIpaTool)
        .invoke_handler(tauri::generate_handler![
            scan_adb_devices,
            scan_ios_devices,
            list_ios_apps,
            lookup_bundle_id,
            erase_ios_device,
            list_network_interfaces,
            start_nurture,
            stop_nurture,
            login_apple_id,
            lookup_app,
            download_ipa
        ])
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}
