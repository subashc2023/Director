// A GUI app on Windows in every build, so no console window opens behind the main one.
#![windows_subsystem = "windows"]

fn main() {
    tauri::Builder::default()
        .run(tauri::generate_context!())
        .expect("Director desktop failed to start");
}
