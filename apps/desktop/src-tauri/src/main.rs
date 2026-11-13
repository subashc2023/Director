// Release builds are GUI apps on Windows: no console window behind the main one.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("Director desktop failed to start");
}
