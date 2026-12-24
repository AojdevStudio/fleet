//! Tauri commands. Every mutation re-emits the fleet view so the UI updates
//! from the same event stream as background polls.

use std::sync::Arc;

use fleet::engine::desired::{ChangeSecrets, ReviewView};
use fleet::engine::{Engine, EngineError};
use fleet::fleet_plan::ChangeRequest;
use fleet::model::{AppConfig, FleetView, OrgAuth, RepoScope, SeeThrough};
use fleet::sync::MutexExt;
use tauri::{AppHandle, Manager, State};

use crate::poller::{Poller, emit_view};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Engine(#[from] EngineError),
    #[error(transparent)]
    T3(#[from] fleet::t3::T3Error),
    #[error("{0}")]
    Invalid(String),
}

impl serde::Serialize for AppError {
    fn serialize<S: serde::Serializer>(&self, s: S) -> std::result::Result<S::Ok, S::Error> {
        s.serialize_str(&self.to_string())
    }
}

type Result<T> = std::result::Result<T, AppError>;
type EngineState<'a> = State<'a, Arc<Engine>>;

/// Picks up `gh auth refresh` / `gh auth login` done since the last poll, then polls every source now.
pub fn refresh(engine: &Engine, poller: &Poller) {
    engine.reload_gh_credentials();
    poller.refresh.notify_waiters();
    engine.refresh_broker();
}

pub fn switch_demo_mode(app: &AppHandle, engine: &Engine, poller: &Poller, on: bool) -> Result<()> {
    engine.set_demo_mode(on)?;
    if !on {
        poller.refresh.notify_waiters();
        engine.refresh_broker();
    }
    emit_view(app, engine);
    Ok(())
}

/// Reads the approved projects on every machine. Changes nothing.
#[tauri::command]
pub async fn read_projects(engine: EngineState<'_>) -> Result<fleet::projects::ProjectsRead> {
    let engine = Arc::clone(&engine);
    tauri::async_runtime::spawn_blocking(move || engine.read_projects())
        .await
        .map_err(|e| AppError::Invalid(e.to_string()))?
        .map_err(AppError::Invalid)
}

/// Reads the last saved health and drift answer. Asks no machine.
#[tauri::command(async)]
pub fn read_checks(engine: EngineState) -> Result<fleet::read_checks::ChecksRead> {
    engine.read_checks().map_err(AppError::Invalid)
}

#[tauri::command]
pub fn get_fleet(engine: EngineState) -> FleetView {
    engine.view()
}

#[tauri::command]
pub fn get_config(engine: EngineState) -> AppConfig {
    engine.config()
}

#[tauri::command]
pub fn refresh_now(engine: EngineState, poller: State<'_, Poller>) {
    refresh(&engine, &poller);
}

#[tauri::command]
pub async fn add_org(
    app: AppHandle,
    engine: EngineState<'_>,
    login: String,
    auth: OrgAuth,
    token: Option<String>,
    repo_scope: RepoScope,
) -> Result<()> {
    engine.add_org(&login, auth, token.as_deref(), repo_scope, None).await?;
    emit_view(&app, &engine);
    Ok(())
}

/// The GitHub CLI's install/login state, for Settings.
#[tauri::command]
pub async fn get_gh_status() -> fleet::gh::GhStatus {
    fleet::gh::status("github.com").await
}

#[tauri::command]
pub async fn use_gh_for_org(app: AppHandle, engine: EngineState<'_>, login: String) -> Result<()> {
    engine.use_gh_for_org(&login).await?;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub async fn update_org_token(app: AppHandle, engine: EngineState<'_>, login: String, token: String) -> Result<()> {
    engine.update_org_token(&login, &token).await?;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub fn set_org_scope(app: AppHandle, engine: EngineState, login: String, repo_scope: RepoScope) -> Result<()> {
    engine.set_org_scope(&login, repo_scope)?;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub async fn remove_org(app: AppHandle, engine: EngineState<'_>, login: String) -> Result<()> {
    engine.remove_org(&login).await?;
    emit_view(&app, &engine);
    Ok(())
}

/// Adds or removes `fleet-priority` on a job's pull request. Fleet's only GitHub write.
#[tauri::command]
pub async fn set_pull_request_priority(
    app: AppHandle,
    engine: EngineState<'_>,
    org: String,
    repo: String,
    number: u64,
    prioritized: bool,
) -> Result<()> {
    engine
        .set_pull_request_priority(&org, &repo, number, prioritized)
        .await?;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub fn set_machine_preferences(
    app: AppHandle,
    engine: EngineState,
    id: String,
    display_name: String,
    description: String,
) -> Result<()> {
    engine.set_machine_preferences(&id, &display_name, &description)?;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub fn set_demo_mode(app: AppHandle, engine: EngineState, poller: State<'_, Poller>, on: bool) -> Result<()> {
    switch_demo_mode(&app, &engine, &poller, on)
}

#[tauri::command]
pub fn set_see_through(engine: EngineState, level: SeeThrough) -> Result<()> {
    Ok(engine.set_see_through(level)?)
}

/// Opens GitHub links in the browser. Only github.com https URLs are allowed.
#[tauri::command]
pub fn open_github_url(url: String) -> Result<()> {
    if !url.starts_with("https://github.com/") {
        return Err(AppError::Invalid("Only github.com links can be opened".into()));
    }
    tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| AppError::Invalid(e.to_string()))
}

/// Starts a T3 Code thread with a stuck job's brief. A local action on this Mac only.
#[tauri::command]
pub async fn send_to_t3(
    engine: EngineState<'_>,
    repo: String,
    title: String,
    brief: String,
) -> Result<fleet::t3::T3Handoff> {
    if engine.config().demo_mode {
        return Err(AppError::Invalid("Turn off demo data to send items to T3 Code.".into()));
    }
    let paths = fleet::t3::T3Paths::find()?;
    Ok(fleet::t3::start_thread(&paths, &repo, &title, &brief).await?)
}

/// Starts a T3 Code thread that fixes a Fleet finding. A local action on this Mac only.
#[tauri::command]
pub async fn send_issue_to_t3(
    engine: EngineState<'_>,
    repo: Option<String>,
    title: String,
    brief: String,
) -> Result<fleet::t3::T3Handoff> {
    let config = engine.config();
    if config.demo_mode {
        return Err(AppError::Invalid("Turn off demo data to send items to T3 Code.".into()));
    }
    let paths = fleet::t3::T3Paths::find()?;
    let project = config.t3_project;
    let org = engine.inventory_org();
    Ok(fleet::t3::start_issue_thread(
        &paths,
        repo.as_deref(),
        project.as_deref(),
        org.as_deref(),
        &title,
        &brief,
    )
    .await?)
}

/// Opens a sent thread: its T3 Code link in the browser, or else its project in the T3 Code app.
#[tauri::command]
pub async fn open_t3_thread(thread_url: Option<String>, project_dir: String) -> Result<()> {
    if let Some(url) = thread_url.as_deref().and_then(fleet::t3::thread_link) {
        return tauri_plugin_opener::open_url(url, None::<&str>).map_err(|e| AppError::Invalid(e.to_string()));
    }
    let paths = fleet::t3::T3Paths::find()?;
    Ok(fleet::t3::open_project(&paths, &project_dir).await?)
}

#[tauri::command]
pub fn set_t3_project(engine: EngineState, project: Option<String>) -> Result<()> {
    Ok(engine.set_t3_project(project)?)
}

#[tauri::command]
pub async fn get_t3_status(engine: EngineState<'_>) -> Result<fleet::t3::T3Status> {
    let config = engine.config();
    let org = engine.inventory_org();
    Ok(fleet::t3::status(config.t3_project.as_deref(), org.as_deref()).await)
}

#[tauri::command]
pub fn get_broker_setting(engine: EngineState) -> Option<fleet::broker::BrokerSetting> {
    engine.broker_setting()
}

/// Both blank removes the setting. The engine wakes the broker poll, which reads the new setting
/// with live data. With demo data the poll starts no read, and a read under way checks for demo
/// data once, just before it sends its request.
#[tauri::command]
pub fn set_broker_setting(app: AppHandle, engine: EngineState, address: String, token_file: String) -> Result<()> {
    engine.set_broker(&address, &token_file)?;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub async fn test_broker_setting(
    engine: EngineState<'_>,
    address: String,
    token_file: String,
) -> Result<fleet::engine::BrokerTestSummary> {
    Ok(engine.test_broker(&address, &token_file).await?)
}

#[tauri::command]
pub async fn set_host_enabled(
    app: AppHandle,
    engine: EngineState<'_>,
    poller: State<'_, Poller>,
    host_id: String,
    enabled: bool,
) -> Result<()> {
    engine.set_host_enabled(&host_id, enabled).await?;
    emit_view(&app, &engine);
    if enabled {
        poller.refresh.notify_waiters();
    }
    Ok(())
}

#[tauri::command]
pub async fn pick_token_file(app: AppHandle) -> Result<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Choose Fleet service token file")
        .set_can_create_directories(false)
        .pick_file(move |picked| {
            let path = picked.and_then(|p| p.into_path().ok()).map(shorten_home);
            let _ = tx.send(path);
        });
    Ok(rx.await.ok().flatten())
}

#[tauri::command]
pub async fn pick_folder(app: AppHandle) -> Result<Option<String>> {
    use tauri_plugin_dialog::DialogExt;
    let (tx, rx) = tokio::sync::oneshot::channel();
    app.dialog()
        .file()
        .set_title("Choose default T3 Code project folder")
        .pick_folder(move |picked| {
            let path = picked.and_then(|p| p.into_path().ok()).map(shorten_home);
            let _ = tx.send(path);
        });
    Ok(rx.await.ok().flatten())
}

#[tauri::command]
pub fn reveal_inventory_file(engine: EngineState) -> Result<()> {
    let path = engine.inventory_path();
    tauri_plugin_opener::reveal_item_in_dir(&path).map_err(|e| AppError::Invalid(e.to_string()))
}

fn shorten_home(path: std::path::PathBuf) -> String {
    if let Some(home) = std::env::var_os("HOME")
        && let Ok(rest) = path.strip_prefix(std::path::Path::new(&home))
    {
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

#[tauri::command]
pub fn get_local_api_status(status: State<'_, crate::local_api::SharedStatus>) -> crate::local_api::LocalApiStatus {
    status.locked().clone()
}

/// Takes effect at next launch (the server isn't restarted live).
#[tauri::command]
pub fn set_local_api(engine: EngineState, on: bool) -> Result<()> {
    Ok(engine.set_local_api(on)?)
}

// Desired state: checks are read-only. Changes run only from a review the user saw,
// and only if the host still matches it; passwords are used once and never stored.

#[tauri::command]
pub async fn desired_refresh(engine: EngineState<'_>, host: Option<String>) -> Result<()> {
    Ok(engine.inner().desired_refresh(host).await?)
}

#[tauri::command]
pub async fn desired_doctor(engine: EngineState<'_>, host: Option<String>) -> Result<()> {
    Ok(engine.inner().desired_doctor(host).await?)
}

#[tauri::command]
pub async fn desired_logs(engine: EngineState<'_>, runner: String, lines: u32) -> Result<String> {
    Ok(engine.desired_logs(runner, lines).await?)
}

#[tauri::command]
pub async fn desired_review(engine: EngineState<'_>, request: ChangeRequest) -> Result<ReviewView> {
    Ok(engine.inner().desired_review(request).await?)
}

#[tauri::command]
pub async fn desired_execute(
    engine: EngineState<'_>,
    review_id: String,
    secrets: ChangeSecrets,
    confirmation: Option<String>,
) -> Result<()> {
    Ok(engine
        .inner()
        .desired_execute(&review_id, secrets, confirmation)
        .await?)
}

#[tauri::command]
pub fn desired_dismiss_operation(engine: EngineState) {
    engine.desired_dismiss_operation()
}

#[tauri::command]
pub async fn set_machine_maintenance(app: AppHandle, engine: EngineState<'_>, id: String, paused: bool) -> Result<()> {
    let owned = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || owned.set_machine_maintenance(&id, paused))
        .await
        .map_err(|e| AppError::Invalid(e.to_string()))??;
    emit_view(&app, &engine);
    Ok(())
}

/// Hide an attention item while the problem the user saw, `fingerprint`, lasts.
#[tauri::command]
pub async fn clear_issue(app: AppHandle, engine: EngineState<'_>, id: String, fingerprint: String) -> Result<()> {
    let owned = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || owned.clear_issue(&id, &fingerprint))
        .await
        .map_err(|e| AppError::Invalid(e.to_string()))??;
    emit_view(&app, &engine);
    Ok(())
}

/// Show a cleared attention item again.
#[tauri::command]
pub async fn restore_issue(app: AppHandle, engine: EngineState<'_>, id: String) -> Result<()> {
    let owned = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || owned.restore_issue(&id))
        .await
        .map_err(|e| AppError::Invalid(e.to_string()))??;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub fn get_monitoring_events(
    engine: EngineState<'_>,
    machine_key: Option<String>,
    before: Option<String>,
) -> Vec<fleet::monitoring::FleetMachineEvent> {
    engine.monitoring_events(machine_key.as_deref(), before.as_deref())
}

#[tauri::command]
pub async fn set_desktop_notifications(app: AppHandle, engine: EngineState<'_>, enabled: bool) -> Result<()> {
    let owned = engine.inner().clone();
    tauri::async_runtime::spawn_blocking(move || owned.set_desktop_notifications(enabled))
        .await
        .map_err(|e| AppError::Invalid(e.to_string()))??;
    emit_view(&app, &engine);
    Ok(())
}

#[tauri::command]
pub fn test_desktop_notification(app: AppHandle) -> Result<()> {
    crate::notifications::test(&app).map_err(AppError::Invalid)
}

#[tauri::command]
pub async fn check_app_update() -> crate::app_update::AppUpdate {
    crate::app_update::check().await
}

#[tauri::command]
pub async fn install_app_update(app: AppHandle, engine: EngineState<'_>) -> Result<()> {
    let path = |p: tauri::Result<std::path::PathBuf>| p.map_err(|e| AppError::Invalid(e.to_string()));
    let cache_dir = path(app.path().app_cache_dir())?;
    let log_dir = path(app.path().app_log_dir())?;
    let lock = engine.hold_changes_for_update()?;
    crate::app_update::install(lock, cache_dir, log_dir)
        .await
        .map_err(AppError::Invalid)
}
