//! Update operations for project annotations and metadata.

use chrono::Utc;
use moonsnap_domain::persistence::atomic_write_json;
use moonsnap_error::error::MoonSnapResult;
use std::fs;
use std::path::Path;
use tauri::command;

use super::{get_app_data_dir, lock_project_file_updates};
use moonsnap_domain::storage::*;

#[command]
pub async fn update_project_annotations(
    app: tauri::AppHandle,
    project_id: String,
    annotations: Vec<Annotation>,
) -> MoonSnapResult<CaptureProject> {
    let base_dir = get_app_data_dir(&app)?;
    let project_file = base_dir
        .join("projects")
        .join(&project_id)
        .join("project.json");
    let _guard = lock_project_file_updates();

    if !project_file.exists() {
        return Err("Project not found".into());
    }

    let content =
        fs::read_to_string(&project_file).map_err(|e| format!("Failed to read project: {}", e))?;

    let mut project: CaptureProject =
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse project: {}", e))?;

    project.annotations = annotations;
    project.updated_at = Utc::now();

    atomic_write_json(&project_file, &project)
        .map_err(|error| format!("Failed to write project: {error}"))?;

    Ok(project)
}

/// Load the metadata sidecar at `projects/{id}/project.json`, apply `apply`,
/// and persist it. When no sidecar exists (e.g. video/GIF items that never had
/// metadata written), a metadata-only sidecar is created first.
pub(crate) fn update_sidecar_metadata(
    base_dir: &Path,
    project_id: &str,
    apply: impl FnOnce(&mut CaptureProject),
) -> MoonSnapResult<CaptureProject> {
    let _guard = lock_project_file_updates();
    let project_dir = base_dir.join("projects").join(project_id);
    let project_file = project_dir.join("project.json");

    let mut project: CaptureProject = if project_file.exists() {
        let content = fs::read_to_string(&project_file)
            .map_err(|e| format!("Failed to read project: {}", e))?;
        serde_json::from_str(&content).map_err(|e| format!("Failed to parse project: {}", e))?
    } else {
        // No project.json exists (e.g. legacy media file) — create a
        // metadata-only sidecar in projects/
        fs::create_dir_all(&project_dir)
            .map_err(|e| format!("Failed to create project dir: {}", e))?;

        let now = Utc::now();
        CaptureProject {
            id: project_id.to_string(),
            created_at: now,
            updated_at: now,
            capture_type: "video".to_string(),
            source: CaptureSource {
                monitor: None,
                window_id: None,
                window_title: None,
                region: None,
            },
            original_image: String::new(),
            dimensions: Dimensions {
                width: 0,
                height: 0,
            },
            annotations: Vec::new(),
            tags: Vec::new(),
            favorite: false,
            folder_id: None,
        }
    };

    apply(&mut project);
    project.updated_at = Utc::now();

    atomic_write_json(&project_file, &project)
        .map_err(|error| format!("Failed to write project: {error}"))?;

    Ok(project)
}

#[command]
pub async fn update_project_metadata(
    app: tauri::AppHandle,
    project_id: String,
    tags: Option<Vec<String>>,
    favorite: Option<bool>,
) -> MoonSnapResult<CaptureProject> {
    let base_dir = get_app_data_dir(&app)?;
    update_sidecar_metadata(&base_dir, &project_id, |project| {
        if let Some(t) = tags {
            project.tags = t;
        }
        if let Some(f) = favorite {
            project.favorite = f;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::update_sidecar_metadata;
    use moonsnap_domain::storage::CaptureProject;
    use std::sync::{Arc, Barrier};

    #[test]
    fn concurrent_metadata_updates_preserve_every_change() {
        const UPDATE_COUNT: usize = 12;

        let directory = tempfile::tempdir().expect("create temp directory");
        let base_dir = directory.path().to_path_buf();
        let barrier = Arc::new(Barrier::new(UPDATE_COUNT));

        let handles: Vec<_> = (0..UPDATE_COUNT)
            .map(|index| {
                let base_dir = base_dir.clone();
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    update_sidecar_metadata(&base_dir, "capture-1", |project| {
                        project.tags.push(format!("tag-{index}"));
                    })
                    .expect("update metadata sidecar");
                })
            })
            .collect();

        for handle in handles {
            handle.join().expect("metadata update thread");
        }

        let project_path = base_dir
            .join("projects")
            .join("capture-1")
            .join("project.json");
        let project: CaptureProject =
            serde_json::from_slice(&std::fs::read(project_path).expect("read metadata sidecar"))
                .expect("parse metadata sidecar");

        assert_eq!(project.tags.len(), UPDATE_COUNT);
        for index in 0..UPDATE_COUNT {
            assert!(project.tags.contains(&format!("tag-{index}")));
        }
    }
}
