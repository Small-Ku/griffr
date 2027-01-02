//! CLI command implementations

pub mod account;
pub mod debug;
pub mod info;
pub mod install;
pub mod launch;
pub mod news;
pub mod setup_persistent_resources;
pub mod uninstall;

pub use account::{activate as account_activate, capture as account_capture};
pub use debug::{
    api_get_latest_game as debug_api_get_latest_game,
    api_get_latest_resources as debug_api_get_latest_resources,
    api_get_media as debug_api_get_media, config_ini as debug_config_ini, detect as debug_detect,
    diff_resource_snapshots as debug_diff_resource_snapshots, fetch_file as debug_fetch_file,
    fetch_game_files as debug_fetch_game_files, fetch_media as debug_fetch_media,
    game_files as debug_game_files, game_icon as debug_game_icon,
    list_resource_files as debug_list_resource_files, res_index as debug_res_index,
    snapshot_resource_state as debug_snapshot_resource_state, vfs_diff as debug_vfs_diff,
    yostar_cdn as debug_yostar_cdn, yostar_config as debug_yostar_config,
    yostar_file_url as debug_yostar_file_url, yostar_manifest as debug_yostar_manifest,
};
pub use info::show as info_show;
pub use install::install;
pub use launch::launch;
pub use news::show as news_show;
mod predownload;
pub use predownload::{
    check as predownload_check, fetch as predownload_fetch, resume as predownload_resume,
};
pub use setup_persistent_resources::setup_persistent_resources;
pub use uninstall::uninstall;
pub(crate) mod update;
mod verify;
pub use update::update;
pub use verify::verify;

async fn run_operation(
    opts: crate::GlobalOptions,
    labels: (&str, &str),
    run: impl AsyncFnOnce(griffr_runtime::commands::OperationContext) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    use griffr_runtime::commands::{CommandEvent, EventSender, OperationContext};
    let bars = crate::progress::LaneProgress::count_and_byte(labels.0, labels.1, opts.verbose);
    let (events, rx) = EventSender::channel();
    let ctx = OperationContext {
        events,
        progress: bars.sender(),
        ..opts.into()
    };
    let renderer = std::thread::spawn(move || -> anyhow::Result<()> {
        while let Some(event) = rx.recv() {
            match event {
                CommandEvent::Launcher(event) => crate::launcher_events::emit(event),
                CommandEvent::Phase(msg) => crate::ui::print_phase(msg),
                CommandEvent::Warning(msg) => crate::ui::print_warning(msg),
                CommandEvent::Info(msg) => crate::ui::print_info(msg),
                CommandEvent::Success(msg) => crate::ui::print_success(msg),
                CommandEvent::DryRun(msg) => crate::ui::print_info(format!("DRY RUN: {msg}")),
                CommandEvent::PatchCheck(report) => crate::ui::print_patch_check(&report),
                CommandEvent::Report(report) => crate::ui::emit_json(&report)?,
            }
        }
        Ok(())
    });
    // Keep the nested operation future off the Windows main thread stack.
    let result = Box::pin(run(ctx)).await;
    bars.finish();
    let rendered = renderer
        .join()
        .map_err(|_| anyhow::anyhow!("command renderer panicked"));
    result?;
    rendered?
}
