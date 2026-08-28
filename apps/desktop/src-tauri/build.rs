use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    // Keep the custom build script stable across normal source edits.
    // tauri-build already emits rerun directives for the specific bundled
    // binaries, so watching the whole directory here just broadens the
    // invalidation surface and causes avoidable rebuilds.
    println!("cargo:rerun-if-changed=build.rs");

    // Ensure FFmpeg binaries are in the binaries folder for Tauri to bundle
    if let Err(e) = ensure_ffmpeg_binaries() {
        eprintln!("Warning: Failed to set up ffmpeg binaries: {}", e);
        eprintln!("The app will download ffmpeg at runtime if not bundled.");
    }

    tauri_build::build()
}

/// Ensure FFmpeg binaries exist in the binaries folder for bundling.
/// Tries multiple sources: existing binaries, ffmpeg-sidecar cache, system PATH.
fn ensure_ffmpeg_binaries() -> Result<(), Box<dyn std::error::Error>> {
    let (ffmpeg_name, ffprobe_name, target_suffix) = if cfg!(target_os = "windows") {
        ("ffmpeg.exe", "ffprobe.exe", "x86_64-pc-windows-msvc.exe")
    } else if cfg!(target_os = "macos") {
        if cfg!(target_arch = "aarch64") {
            ("ffmpeg", "ffprobe", "aarch64-apple-darwin")
        } else {
            ("ffmpeg", "ffprobe", "x86_64-apple-darwin")
        }
    } else {
        ("ffmpeg", "ffprobe", "x86_64-unknown-linux-gnu")
    };

    let binaries_dir = PathBuf::from("binaries");
    let ffmpeg_dest = binaries_dir.join(format!("ffmpeg-{}", target_suffix));
    let ffprobe_dest = binaries_dir.join(format!("ffprobe-{}", target_suffix));

    fs::create_dir_all(&binaries_dir)?;

    // Native FFmpeg bindings load the shared runtime before the app starts, so
    // the DLLs must be staged even when the sidecar executables already exist.
    // FFMPEG_DIR is the source used by release CI and local shared builds.
    copy_ffmpeg_dir_windows_dlls(&binaries_dir)?;

    // If binaries already exist, we're done
    if ffmpeg_dest.exists() && ffprobe_dest.exists() {
        println!("cargo:warning=FFmpeg binaries already present");
        return Ok(());
    }

    // Try 1: Download via ffmpeg-sidecar
    println!("cargo:warning=Downloading FFmpeg via ffmpeg-sidecar...");
    if ffmpeg_sidecar::download::auto_download().is_ok() {
        // Check common cache locations
        let cache_dirs = get_possible_cache_dirs();
        for cache_dir in cache_dirs {
            let ffmpeg_src = cache_dir.join(ffmpeg_name);
            let ffprobe_src = cache_dir.join(ffprobe_name);
            if ffmpeg_src.exists() {
                fs::copy(&ffmpeg_src, &ffmpeg_dest)?;
                println!("cargo:warning=Copied ffmpeg from {:?}", cache_dir);
                if ffprobe_src.exists() {
                    fs::copy(&ffprobe_src, &ffprobe_dest)?;
                }
                copy_adjacent_windows_dlls(&ffmpeg_src, &binaries_dir)?;
                return Ok(());
            }
        }
    }

    // Try 2: Copy from system PATH
    if let Some(system_ffmpeg) = find_in_path(ffmpeg_name) {
        fs::copy(&system_ffmpeg, &ffmpeg_dest)?;
        println!(
            "cargo:warning=Copied ffmpeg from system PATH: {:?}",
            system_ffmpeg
        );

        if let Some(system_ffprobe) = find_in_path(ffprobe_name) {
            fs::copy(&system_ffprobe, &ffprobe_dest)?;
        }
        copy_adjacent_windows_dlls(&system_ffmpeg, &binaries_dir)?;
        return Ok(());
    }

    Err("Could not find or download FFmpeg".into())
}

#[cfg(target_os = "windows")]
fn copy_ffmpeg_dir_windows_dlls(binaries_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let Ok(ffmpeg_dir) = std::env::var("FFMPEG_DIR") else {
        return Ok(());
    };

    let ffmpeg_executable = PathBuf::from(ffmpeg_dir).join("bin").join("ffmpeg.exe");
    if ffmpeg_executable.exists() {
        copy_adjacent_windows_dlls(&ffmpeg_executable, binaries_dir)?;
    }

    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn copy_ffmpeg_dir_windows_dlls(_binaries_dir: &Path) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}

/// Get possible FFmpeg cache directories
fn get_possible_cache_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    // ffmpeg-sidecar default cache
    if let Ok(sidecar_dir) = ffmpeg_sidecar::paths::sidecar_dir() {
        dirs.push(sidecar_dir);
    }

    #[cfg(target_os = "windows")]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            dirs.push(PathBuf::from(&local).join("ffmpeg-sidecar"));
            dirs.push(PathBuf::from(&local).join("ffmpeg"));
        }
    }

    #[cfg(not(target_os = "windows"))]
    {
        if let Some(data_dir) = dirs::data_local_dir() {
            dirs.push(data_dir.join("ffmpeg-sidecar"));
        }
    }

    dirs
}

/// Find an executable in system PATH
fn find_in_path(name: &str) -> Option<PathBuf> {
    #[cfg(target_os = "windows")]
    let cmd = "where";
    #[cfg(not(target_os = "windows"))]
    let cmd = "which";

    Command::new(cmd)
        .arg(name)
        .output()
        .ok()
        .and_then(|output| {
            if output.status.success() {
                let path_str = String::from_utf8_lossy(&output.stdout);
                let first_line = path_str.lines().next()?.trim();
                if !first_line.is_empty() {
                    let path = PathBuf::from(first_line);
                    if path.exists() {
                        return Some(path);
                    }
                }
            }
            None
        })
}

#[cfg(target_os = "windows")]
fn copy_adjacent_windows_dlls(
    ffmpeg_src: &Path,
    binaries_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(source_dir) = ffmpeg_src.parent() else {
        return Ok(());
    };

    let mut copied_count = 0_u64;
    for entry in fs::read_dir(source_dir)? {
        let entry = entry?;
        let path = entry.path();
        let is_dll = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("dll"));

        if !is_dll {
            continue;
        }

        if let Some(file_name) = path.file_name() {
            fs::copy(&path, binaries_dir.join(file_name))?;
            copied_count += 1;
        }
    }

    println!(
        "cargo:warning=Copied {} FFmpeg DLL(s) from {:?}",
        copied_count, source_dir
    );
    Ok(())
}

#[cfg(not(target_os = "windows"))]
fn copy_adjacent_windows_dlls(
    _ffmpeg_src: &Path,
    _binaries_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
}
