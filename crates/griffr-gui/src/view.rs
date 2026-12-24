use super::chrome::{CAPTION_GAP, CAPTION_SIZE, INSET};
use super::{ask_operation, client, fixture, inspect, perform, Model, ACTIVE_JOB};
use freya::prelude::*;
use freya::winit::window::ResizeDirection;
use griffr_core::ProgressPhase;
use griffr_gui::{
    client::{Action, Primary, Snapshot},
    presentation::{byte_label, LaneStatus, LaneView},
};
use std::sync::atomic::Ordering;
use std::{collections::BTreeMap, path::PathBuf};

type Rgb = (u8, u8, u8);
const PANEL: (u8, u8, u8, u8) = (20, 22, 25, 190);
const WHITE: Rgb = (250, 250, 250);
const MUTED: Rgb = (200, 203, 208);

fn colors(s: &Snapshot) -> (Rgb, Rgb) {
    if s.local.known_game.as_deref() == Some("endfield") {
        ((246, 207, 84), (255, 226, 119))
    } else {
        ((35, 186, 239), (97, 211, 247))
    }
}
fn pill(text: impl Into<String>, enabled: bool, accent: Rgb, hover: Rgb) -> Button {
    Button::new()
        .filled()
        .width(Size::px(232.))
        .height(Size::px(60.))
        .corner_radius(30.)
        .enabled(enabled)
        .background(accent)
        .hover_background(hover)
        .color((18, 23, 26))
        .child(
            label()
                .text(text.into())
                .font_size(16.)
                .font_weight(FontWeight::BOLD),
        )
}
fn utility(text: impl Into<String>, enabled: bool) -> Button {
    Button::new()
        .filled()
        .height(Size::px(40.))
        .corner_radius(20.)
        .enabled(enabled)
        .background((15, 17, 20, 210))
        .hover_background((50, 53, 58))
        .color(WHITE)
        .child(label().text(text.into()).font_size(13.))
}
fn menu_item(text: &'static str, enabled: bool) -> Button {
    Button::new()
        .flat()
        .width(Size::fill())
        .height(Size::px(40.))
        .padding((0., 10.))
        .corner_radius(6.)
        .enabled(enabled)
        .background((20, 22, 25, 0))
        .hover_background((255, 255, 255, 28))
        .color(WHITE)
        .child(
            rect()
                .width(Size::fill())
                .child(label().text(text).font_size(14.)),
        )
}
fn game_name(s: &Snapshot) -> &'static str {
    if s.local.known_game.as_deref() == Some("endfield") {
        "Arknights: Endfield"
    } else {
        "Arknights"
    }
}
fn concise_identity(s: &Snapshot) -> String {
    format!(
        "{} · {}",
        s.local.display_channel(),
        s.local.version.as_deref().unwrap_or("—")
    )
}
fn action_status(a: Action) -> &'static str {
    match a {
        Action::Launch => "正在啟動遊戲",
        Action::LaunchPreflight => "正在檢查啟動條件",
        Action::UpdatePreview => "正在計算更新內容",
        Action::VerifyPreview => "正在計算驗證內容",
        Action::Update => "正在更新遊戲",
        Action::Recover => "正在繼續更新",
        Action::Verify => "正在驗證遊戲",
        Action::Repair => "正在修復遊戲",
    }
}
fn action_text(p: Primary) -> &'static str {
    match p {
        Primary::Launch => "開始遊戲",
        Primary::PreviewUpdate => "更新遊戲",
        Primary::ResumePatch => "繼續更新",
        Primary::ResumeUpdate => "繼續更新",
        Primary::ResumeRepair => "繼續修復",
        Primary::Blocked => "無法啟動",
        Primary::Retry => "重新整理",
    }
}
pub(super) fn app() -> impl IntoElement {
    use_init_theme(dark_theme);
    let mut model = use_state(Model::initial);
    let draft = use_state(String::new);
    let mut library_open = use_state(|| false);
    let mut options = use_state(|| false);
    let mut group = use_state(|| None::<String>);
    let m = model.read().clone();
    let known_groups: Vec<String> = grouped_paths(&m)
        .into_keys()
        .filter_map(|name| match name.as_str() {
            "Arknights" => Some("arknights".into()),
            "Endfield" => Some("endfield".into()),
            _ => None,
        })
        .collect();
    use_side_effect_with_deps(&known_groups, move |games| {
        let pending = games.clone();
        if pending.is_empty() {
            return;
        }
        let (sender, receiver) = async_channel::bounded(2);
        let source = client().clone();
        std::thread::spawn(move || {
            for game in pending {
                if let Some(path) = source.game_icon(&game) {
                    let _ = sender.send_blocking((game, path));
                }
            }
        });
        spawn_in_window(async move {
            while let Ok((game, path)) = receiver.recv().await {
                model.write().icons.insert(game, path);
            }
        });
    });
    let in_library = *library_open.read() || (m.snapshot.is_none() && m.selected.is_none());
    let size = *Platform::get().current_window().root_size.read();
    let mut maximized = use_state(|| false);
    use_side_effect_with_deps(&size, move |_| {
        Platform::get().with_window(Platform::window_id(), move |w| {
            maximized.set(w.is_maximized());
        })
    });
    let page = if in_library {
        library_view(&m, model, draft, library_open, options, group).into_element()
    } else if m.snapshot.is_none() {
        let selected = m.selected.clone();
        let retry = selected.clone();
        rect()
            .width(Size::fill())
            .height(Size::fill())
            .background((28, 30, 32))
            .child(
                rect()
                    .position(Position::new_absolute().bottom(40.).left(40.))
                    .width(Size::px((size.width - RAIL_WIDTH - 80.).max(0.)))
                    .padding(20.)
                    .spacing(8.)
                    .corner_radius(16.)
                    .background(PANEL)
                    .child(
                        label()
                            .text(if m.busy {
                                "正在檢查遊戲"
                            } else {
                                "無法讀取遊戲"
                            })
                            .font_size(24.)
                            .font_weight(FontWeight::BOLD)
                            .color(WHITE),
                    )
                    .child(
                        label()
                            .text(
                                selected
                                    .as_ref()
                                    .map(|p| {
                                        m.labels
                                            .get(p)
                                            .cloned()
                                            .unwrap_or_else(|| p.display().to_string())
                                    })
                                    .unwrap_or_default(),
                            )
                            .font_size(14.)
                            .color(MUTED),
                    )
                    .child(
                        label()
                            .text(
                                m.error
                                    .clone()
                                    .unwrap_or_else(|| "正在讀取安裝狀態與版本…".into()),
                            )
                            .font_size(13.)
                            .color(MUTED),
                    )
                    .child(utility("重試", !m.busy).on_press(move |_| {
                        if let Some(p) = &retry {
                            inspect(model, p.clone());
                        }
                    })),
            )
            .into_element()
    } else {
        let s = m.snapshot.as_ref().unwrap();
        let own_backdrop = m.media.get(&s.local.path).cloned();
        let has_backdrop = own_backdrop.is_some();
        let backdrop = own_backdrop.or_else(|| {
            (!m.media_checked.contains(&s.local.path))
                .then(|| m.previous_media.clone())
                .flatten()
        });
        let current = m.snapshot_is_current();
        let requested = m.selected.clone().unwrap_or_else(|| s.local.path.clone());
        let pending_label = m
            .labels
            .get(&requested)
            .cloned()
            .unwrap_or_else(|| requested.display().to_string());
        let (accent, hover) = colors(s);
        let p = s.primary();
        let path = s.local.path.clone();
        let retry_path = path.clone();
        let mut screen = rect()
            .width(Size::fill())
            .height(Size::fill())
            .background((28, 30, 32));
        if let Some(img) = backdrop {
            screen = screen.child(
                ImageViewer::new(img)
                    .width(Size::fill())
                    .height(Size::fill())
                    .position(Position::new_absolute().top(0.).left(0.))
                    .aspect_ratio(AspectRatio::Max)
                    .image_cover(ImageCover::Fill)
                    .loading_placeholder(
                        rect()
                            .width(Size::fill())
                            .height(Size::fill())
                            .background((28, 30, 32)),
                    ),
            );
        }
        if !has_backdrop {
            screen = screen.child(
                rect()
                    .position(Position::new_absolute().top(24.).left(24.))
                    .child(
                        label()
                            .text(game_name(s))
                            .font_size(25.)
                            .font_weight(FontWeight::BOLD)
                            .color(WHITE),
                    )
                    .child(
                        label()
                            .text(if m.media_checked.contains(&s.local.path) {
                                "背景暫不可用"
                            } else {
                                "正在載入背景…"
                            })
                            .font_size(12.)
                            .color(MUTED),
                    ),
            );
        }
        if fixture() {
            screen = screen.child(
                rect()
                    .position(Position::new_absolute().top(72.).left(24.))
                    .padding(4.)
                    .background((10, 12, 14))
                    .corner_radius(3.)
                    .child(label().text("TEST FIXTURE").font_size(10.).color(WHITE)),
            );
        }
        let mut content = rect()
            .position(Position::new_absolute().bottom(124.).right(44.))
            .width(Size::px(if *options.read() && current && !m.busy {
                236.
            } else {
                360.
            }))
            .spacing(8.)
            .cross_align(Alignment::End);
        if *options.read() && current && !m.busy {
            let can_repair = matches!(
                p,
                Primary::Launch | Primary::PreviewUpdate | Primary::ResumeRepair
            );
            let mut panel = sheet()
                .padding(10.)
                .spacing(3.)
                .corner_radius(10.)
                .child(
                    label()
                        .text("管理遊戲")
                        .font_size(16.)
                        .font_weight(FontWeight::BOLD),
                )
                .child(
                    label()
                        .text(s.local.path.display().to_string())
                        .max_lines(2)
                        .font_size(11.)
                        .color(MUTED),
                )
                .child(menu_item("重新整理", !m.busy).on_press(move |_| {
                    *options.write() = false;
                    inspect(model, path.clone());
                }))
                .child(menu_item("驗證檔案", !m.busy).on_press(move |_| {
                    *options.write() = false;
                    perform(model, Action::Verify)
                }))
                .child(
                    menu_item("修復檔案", !m.busy && can_repair).on_press(move |_| {
                        *options.write() = false;
                        ask_operation(model, Action::Repair)
                    }),
                );
            if let Err(e) = &s.preflight {
                panel = panel.child(
                    label()
                        .text(e.chars().take(145).collect::<String>())
                        .font_size(12.)
                        .color(MUTED),
                );
            }
            if let Err(e) = &s.update {
                panel = panel.child(
                    label()
                        .text(e.chars().take(145).collect::<String>())
                        .font_size(12.)
                        .color(MUTED),
                );
            }
            content = content.child(panel);
        }
        if let Some(confirm) = &m.confirmation {
            let action = confirm.action;
            let mut panel = sheet().child(
                label()
                    .text(match action {
                        Action::Update => "確認更新",
                        Action::Recover => "繼續中斷的更新",
                        Action::Repair => "確認修復",
                        _ => "確認操作",
                    })
                    .font_size(20.)
                    .font_weight(FontWeight::BOLD),
            );
            if let Some(plan) = &confirm.plan {
                panel = panel
                    .child(
                        label()
                            .text(format!("{}  →  {}", plan.from_version, plan.target_version))
                            .font_size(15.),
                    )
                    .child(
                        rect()
                            .horizontal()
                            .width(Size::fill())
                            .spacing(20.)
                            .child(metric(
                                "下載大小",
                                plan.declared_transfer_bytes
                                    .map(byte_label)
                                    .unwrap_or("Unknown".into()),
                            ))
                            .child(metric(
                                "可用空間",
                                plan.available_install_bytes
                                    .map(byte_label)
                                    .unwrap_or("Unknown".into()),
                            )),
                    )
                    .child(
                        label()
                            .text("尖峰磁碟用量：未確定")
                            .font_size(12.)
                            .color(MUTED),
                    );
            } else {
                panel = panel.child(
                    label()
                        .text("將繼續修改現有遊戲檔案。")
                        .font_size(13.)
                        .color(MUTED),
                );
            }
            content = content.child(panel);
            screen = screen.child(
                footer_frame(size.width)
                    .child(
                        rect()
                            .width(Size::flex(1.))
                            .spacing(5.)
                            .child(
                                label()
                                    .text(game_name(s))
                                    .font_size(18.)
                                    .font_weight(FontWeight::BOLD)
                                    .color(WHITE),
                            )
                            .child(
                                label()
                                    .text(concise_identity(s))
                                    .font_size(12.)
                                    .color(MUTED),
                            ),
                    )
                    .child(
                        utility("取消", !m.busy)
                            .on_press(move |_| model.write().confirmation = None),
                    )
                    .child(
                        pill("確認", !m.busy, accent, hover)
                            .on_press(move |_| perform(model, action)),
                    ),
            );
        } else {
            let mut notice = sheet();
            let mut shown = false;
            if m.busy {
                shown = true;
                notice = notice.child(
                    label()
                        .text(m.running.map(action_status).unwrap_or("正在檢查安裝"))
                        .font_size(16.)
                        .font_weight(FontWeight::BOLD),
                );
                if m.lanes.is_empty() {
                    notice = notice.child(label().text("正在準備…").font_size(12.).color(MUTED))
                }
                for lane in &m.lanes {
                    notice = notice.child(progress(lane, accent));
                }
            } else if let Some(error) = &m.error {
                shown = true;
                notice = notice.child(
                    label()
                        .text(error.chars().take(250).collect::<String>())
                        .font_size(13.)
                        .color(WHITE),
                );
            } else if let Some((issues, _)) = m.integrity {
                shown = true;
                notice = notice.child(
                    label()
                        .text(format!("{issues} integrity issue(s) remaining"))
                        .font_size(14.),
                );
            } else if current
                && matches!(
                    p,
                    Primary::ResumePatch
                        | Primary::ResumeUpdate
                        | Primary::ResumeRepair
                        | Primary::Blocked
                )
            {
                shown = true;
                notice = notice.child(
                    label()
                        .text(if p == Primary::Blocked {
                            "遊戲需要檢查"
                        } else {
                            "上次更新未完成"
                        })
                        .font_size(13.),
                );
            } else if current && p == Primary::Launch && s.update.is_err() {
                shown = true;
                notice = notice.child(label().text("離線 · 可啟動").font_size(12.).color(MUTED));
            }
            if shown && !*options.read() {
                content = content.child(notice)
            }
            let button = if m.busy {
                pill("處理中…", false, accent, hover)
            } else if !current {
                pill("重新檢查", true, accent, hover)
                    .on_press(move |_| inspect(model, requested.clone()))
            } else {
                match p {
                    Primary::Launch => pill(action_text(p), true, accent, hover)
                        .on_press(move |_| perform(model, Action::Launch)),
                    Primary::PreviewUpdate => pill(action_text(p), true, accent, hover)
                        .on_press(move |_| perform(model, Action::UpdatePreview)),
                    Primary::ResumePatch => pill(action_text(p), true, accent, hover)
                        .on_press(move |_| ask_operation(model, Action::Recover)),
                    Primary::ResumeUpdate => pill(action_text(p), true, accent, hover)
                        .on_press(move |_| ask_operation(model, Action::Update)),
                    Primary::ResumeRepair => pill(action_text(p), true, accent, hover)
                        .on_press(move |_| ask_operation(model, Action::Repair)),
                    Primary::Retry => pill(action_text(p), true, accent, hover)
                        .on_press(move |_| inspect(model, retry_path.clone())),
                    Primary::Blocked => pill(action_text(p), false, accent, hover),
                }
            };
            let game = if s.local.known_game.as_deref() == Some("endfield") {
                "Endfield"
            } else {
                "Arknights"
            }
            .to_owned();
            let identity = if current {
                concise_identity(s)
            } else {
                pending_label
            };
            let title = if current {
                game_name(s)
            } else if m.busy {
                "正在切換遊戲"
            } else {
                "無法讀取遊戲"
            };
            let footer = footer_frame(size.width)
                .child(
                    rect()
                        .width(Size::flex(1.))
                        .spacing(5.)
                        .child(
                            label()
                                .text(title)
                                .font_size(18.)
                                .font_weight(FontWeight::BOLD)
                                .color(WHITE),
                        )
                        .child(
                            Button::new()
                                .flat()
                                .height(Size::px(28.))
                                .padding((2., 4.))
                                .color(MUTED)
                                .enabled(current && !m.busy)
                                .child(label().text(identity).font_size(12.).max_lines(1))
                                .on_press(move |_| {
                                    *group.write() = Some(game.clone());
                                    *library_open.write() = true;
                                    *options.write() = false;
                                }),
                        ),
                )
                .child(
                    rect()
                        .horizontal()
                        .spacing(0.)
                        .cross_align(Alignment::Center)
                        .padding((0., 4., 0., 0.))
                        .corner_radius(30.)
                        .background(accent)
                        .child(button)
                        .child(
                            TooltipContainer::new(Tooltip::new_text("遊戲設定")).child(
                                Button::new()
                                    .filled()
                                    .width(Size::px(52.))
                                    .height(Size::px(52.))
                                    .corner_radius(26.)
                                    .background((20, 22, 25, 215))
                                    .hover_background((48, 50, 55))
                                    .enabled(current && !m.busy)
                                    .child(icon(SETTINGS_ICON, "遊戲設定"))
                                    .on_press(move |_| {
                                        let was = *options.read();
                                        *options.write() = !was;
                                    }),
                            ),
                        ),
                );
            screen = screen.child(footer);
        }
        screen.child(content).into_element()
    };
    let mut root = rect()
        .width(Size::fill())
        .height(Size::fill())
        .horizontal()
        .content(Content::Flex)
        .background((19, 21, 24))
        .on_global_key_down(move |e: Event<KeyboardEventData>| {
            if model.read().busy {
                return;
            }
            if e.key == Key::Named(NamedKey::Escape) {
                if model.read().confirmation.is_some() {
                    model.write().confirmation = None;
                } else if *options.read() {
                    *options.write() = false;
                } else if *library_open.read() && model.read().snapshot.is_some() {
                    *library_open.write() = false;
                }
            } else if e.key == Key::Named(NamedKey::F5) {
                let target = model.read().selected.clone();
                if let Some(path) = target {
                    *options.write() = false;
                    *library_open.write() = false;
                    inspect(model, path);
                }
            }
        })
        .child(game_rail(
            &m,
            model,
            library_open,
            options,
            group,
            in_library,
        ))
        .child(
            rect()
                .width(Size::flex(1.))
                .height(Size::fill())
                .child(page),
        )
        // Transparent drag strip only over the non-interactive top part of the artwork.
        .child(
            rect()
                .position(Position::new_global().top(6.).left(RAIL_WIDTH))
                .width(Size::px((size.width - RAIL_WIDTH - 200.).max(0.)))
                .height(Size::px(44.))
                .layer(10)
                .window_drag(),
        )
        .child(window_controls(*maximized.read(), !m.busy));
    if !*maximized.read() {
        for (direction, pos, w, h) in resize_regions(size.width, size.height) {
            root = root.child(
                rect()
                    .position(pos)
                    .width(Size::px(w))
                    .height(Size::px(h))
                    .layer(20)
                    .cursor(freya::winit::window::CursorIcon::from(direction))
                    .on_pointer_down(move |e: Event<PointerEventData>| {
                        if e.button() == Some(MouseButton::Left) {
                            Platform::get().with_window(Platform::window_id(), move |w| {
                                let _ = w.drag_resize_window(direction);
                            });
                        }
                    }),
            );
        }
    }
    root
}
const RAIL_WIDTH: f32 = 84.;
const MIN_ICON: &[u8] = include_bytes!("../assets/chrome/minimize.svg");
const MAX_ICON: &[u8] = include_bytes!("../assets/chrome/maximize.svg");
const RESTORE_ICON: &[u8] = include_bytes!("../assets/chrome/restore.svg");
const CLOSE_ICON: &[u8] = include_bytes!("../assets/chrome/close.svg");
const LIBRARY_ICON: &[u8] = include_bytes!("../assets/chrome/library.svg");
const SETTINGS_ICON: &[u8] = include_bytes!("../assets/chrome/settings.svg");
fn icon(data: &'static [u8], name: &'static str) -> SvgViewer {
    SvgViewer::new(data)
        .width(Size::px(19.))
        .height(Size::px(19.))
        .show_loader(false)
        .a11y_alt(name)
}
fn chrome_button(data: &'static [u8], name: &'static str, enabled: bool, close: bool) -> Button {
    Button::new()
        .filled()
        .width(Size::px(CAPTION_SIZE))
        .height(Size::px(CAPTION_SIZE))
        .corner_radius(CAPTION_SIZE / 2.)
        .background((14, 16, 18, 215))
        .hover_background(if close { (190, 43, 54) } else { (58, 60, 64) })
        .enabled(enabled)
        .child(icon(data, name))
}
fn window_controls(maximized: bool, close_enabled: bool) -> impl IntoElement {
    rect()
        .position(Position::new_global().top(INSET).right(INSET))
        .layer(30)
        .horizontal()
        .spacing(CAPTION_GAP)
        .child(TooltipContainer::new(Tooltip::new_text("最小化")).child(
            chrome_button(MIN_ICON, "最小化", true, false).on_press(|_| {
                Platform::get().with_window(Platform::window_id(), |w| w.set_minimized(true))
            }),
        ))
        .child(
            TooltipContainer::new(Tooltip::new_text(if maximized {
                "還原"
            } else {
                "最大化"
            }))
            .child(
                chrome_button(
                    if maximized { RESTORE_ICON } else { MAX_ICON },
                    if maximized { "還原" } else { "最大化" },
                    true,
                    false,
                )
                .on_press(|_| {
                    Platform::get().with_window(Platform::window_id(), |w| {
                        w.set_maximized(!w.is_maximized())
                    })
                }),
            ),
        )
        .child(TooltipContainer::new(Tooltip::new_text("關閉")).child(
            chrome_button(CLOSE_ICON, "關閉", close_enabled, true).on_press(|_| {
                // Freya programmatic close bypasses its native on_close hook.
                if !ACTIVE_JOB.load(Ordering::Acquire) {
                    Platform::get().close_window(Platform::window_id());
                }
            }),
        ))
}
fn resize_regions(w: f32, h: f32) -> [(ResizeDirection, Position, f32, f32); 8] {
    use ResizeDirection::*;
    let edge = 5.;
    let corner = 12.;
    [
        (
            North,
            Position::new_global().top(0.).left(corner),
            (w - 2. * corner).max(0.),
            edge,
        ),
        (
            South,
            Position::new_global().bottom(0.).left(corner),
            (w - 2. * corner).max(0.),
            edge,
        ),
        (
            West,
            Position::new_global().left(0.).top(corner),
            edge,
            (h - 2. * corner).max(0.),
        ),
        (
            East,
            Position::new_global().right(0.).top(corner),
            edge,
            (h - 2. * corner).max(0.),
        ),
        (
            NorthWest,
            Position::new_global().top(0.).left(0.),
            corner,
            corner,
        ),
        (
            NorthEast,
            Position::new_global().top(0.).right(0.),
            corner,
            corner,
        ),
        (
            SouthWest,
            Position::new_global().bottom(0.).left(0.),
            corner,
            corner,
        ),
        (
            SouthEast,
            Position::new_global().bottom(0.).right(0.),
            corner,
            corner,
        ),
    ]
}
fn grouped_paths(m: &Model) -> BTreeMap<String, Vec<PathBuf>> {
    let mut groups = BTreeMap::<String, Vec<PathBuf>>::new();
    for p in &m.paths {
        let label = m
            .labels
            .get(p)
            .map(String::as_str)
            .unwrap_or("未辨識的安裝");
        let (name, _) = label.split_once(" · ").unwrap_or((label, ""));
        groups.entry(name.to_owned()).or_default().push(p.clone());
    }
    groups
}
fn game_rail(
    m: &Model,
    model: State<Model>,
    mut open: State<bool>,
    mut options: State<bool>,
    mut group: State<Option<String>>,
    in_library: bool,
) -> impl IntoElement {
    let selected = m
        .selected
        .as_ref()
        .and_then(|p| m.labels.get(p))
        .and_then(|s| s.split_once(" · ").map(|(name, _)| name))
        .or_else(|| {
            m.snapshot.as_ref().map(|s| {
                if s.local.known_game.as_deref() == Some("endfield") {
                    "Endfield"
                } else {
                    "Arknights"
                }
            })
        });
    let selected_group = group.read().clone();
    let mut items = rect().width(Size::fill()).spacing(8.);
    for (name, paths) in grouped_paths(m) {
        let current = if in_library {
            selected_group.as_deref() == Some(name.as_str())
        } else {
            selected == Some(name.as_str())
        };
        let (short, code, accent): (&str, &str, Rgb) = match name.as_str() {
            "Arknights" => ("明日方舟", "AK", (35, 186, 239)),
            "Endfield" => ("終末地", "EF", (246, 207, 84)),
            _ => ("其他", "?", (180, 184, 190)),
        };
        let target = m
            .last_by_game
            .get(&name)
            .filter(|p| paths.contains(p))
            .cloned()
            .or_else(|| (paths.len() == 1).then(|| paths[0].clone()));
        let asset = match name.as_str() {
            "Arknights" => m.icons.get("arknights"),
            "Endfield" => m.icons.get("endfield"),
            _ => None,
        }
        .cloned();
        let n = name.clone();
        items = items.child(
            rect()
                .width(Size::fill())
                .horizontal()
                .spacing(3.)
                .child(
                    rect()
                        .width(Size::px(3.))
                        .height(Size::px(68.))
                        .corner_radius(1.5)
                        .background(if current { accent } else { (22, 24, 27) }),
                )
                .child(
                    TooltipContainer::new(Tooltip::new_text(name)).child(
                        Button::new()
                            .flat()
                            .width(Size::px(64.))
                            .height(Size::px(68.))
                            .padding(0.)
                            .corner_radius(12.)
                            .background(if current { (48, 52, 56) } else { (22, 24, 27) })
                            .hover_background((47, 49, 53))
                            .enabled(!m.busy)
                            .on_press(move |_| {
                                *options.write() = false;
                                if let Some(p) = target.as_ref() {
                                    *open.write() = false;
                                    inspect(model, p.clone());
                                } else {
                                    *group.write() = Some(n.clone());
                                    *open.write() = true;
                                }
                            })
                            .child(
                                rect()
                                    .width(Size::fill())
                                    .spacing(4.)
                                    .center()
                                    .child(if let Some(path) = asset {
                                        rect()
                                            .width(Size::px(35.))
                                            .height(Size::px(35.))
                                            .corner_radius(8.)
                                            .overflow(Overflow::Clip)
                                            .background((241, 242, 244))
                                            .center()
                                            .child(
                                                ImageViewer::new(path)
                                                    .width(Size::fill())
                                                    .height(Size::fill())
                                                    .aspect_ratio(AspectRatio::Min)
                                                    .image_cover(ImageCover::Center)
                                                    .a11y_alt(short),
                                            )
                                            .into_element()
                                    } else {
                                        rect()
                                            .width(Size::px(35.))
                                            .height(Size::px(35.))
                                            .corner_radius(8.)
                                            .center()
                                            .background(if current { accent } else { (62, 65, 70) })
                                            .child(
                                                label()
                                                    .text(code)
                                                    .font_size(15.)
                                                    .font_weight(FontWeight::BOLD)
                                                    .color(if current {
                                                        (18, 22, 25)
                                                    } else {
                                                        WHITE
                                                    }),
                                            )
                                            .into_element()
                                    })
                                    .child(
                                        label()
                                            .text(short)
                                            .max_lines(1)
                                            .font_size(11.)
                                            .color(WHITE),
                                    ),
                            ),
                    ),
                ),
        );
    }
    rect()
        .width(Size::px(RAIL_WIDTH))
        .height(Size::fill())
        .padding(7.)
        .spacing(11.)
        .content(Content::Flex)
        .background((22, 24, 27))
        .color(WHITE)
        .child(
            rect()
                .width(Size::fill())
                .height(Size::px(38.))
                .window_drag()
                .center()
                .child(
                    label()
                        .text("GRIFFR")
                        .font_size(12.)
                        .font_weight(FontWeight::BOLD),
                ),
        )
        .child(ScrollView::new().height(Size::flex(1.)).child(items))
        .child(
            TooltipContainer::new(Tooltip::new_text("所有遊戲")).child(
                Button::new()
                    .flat()
                    .width(Size::fill())
                    .height(Size::px(58.))
                    .padding(0.)
                    .corner_radius(10.)
                    .enabled(!m.busy)
                    .background(if in_library && selected_group.is_none() {
                        (48, 52, 56)
                    } else {
                        (22, 24, 27)
                    })
                    .hover_background((47, 49, 53))
                    .on_press(move |_| {
                        *open.write() = true;
                        *group.write() = None;
                        *options.write() = false;
                    })
                    .child(
                        rect()
                            .center()
                            .spacing(4.)
                            .child(icon(LIBRARY_ICON, "所有遊戲"))
                            .child(label().text("所有遊戲").max_lines(1).font_size(11.)),
                    ),
            ),
        )
}

fn footer_frame(width: f32) -> Rect {
    rect()
        .position(Position::new_absolute().bottom(28.).left(32.))
        .width(Size::px((width - RAIL_WIDTH - 76.).max(0.)))
        .horizontal()
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .padding((12., 16.))
        .spacing(12.)
        .corner_radius(18.)
        .background((20, 22, 25, 154))
}

fn sheet() -> Rect {
    rect()
        .width(Size::fill())
        .padding(16.)
        .spacing(10.)
        .corner_radius(16.)
        .background(PANEL)
        .color(WHITE)
}
fn metric(name: &'static str, value: String) -> impl IntoElement {
    rect()
        .spacing(4.)
        .child(label().text(name).font_size(12.).color(MUTED))
        .child(
            label()
                .text(value)
                .font_size(20.)
                .font_weight(FontWeight::BOLD),
        )
}
fn library_view(
    m: &Model,
    model: State<Model>,
    draft: State<String>,
    mut open: State<bool>,
    mut options: State<bool>,
    mut selected_group: State<Option<String>>,
) -> impl IntoElement {
    let groups = grouped_paths(m);
    let selected = selected_group.read().clone();
    let mut list = rect().width(Size::fill()).spacing(12.);
    if groups.is_empty() {
        list = list.child(
            rect()
                .width(Size::fill())
                .padding(20.)
                .spacing(8.)
                .corner_radius(12.)
                .background(PANEL)
                .child(
                    label()
                        .text("尚未加入遊戲")
                        .font_size(20.)
                        .font_weight(FontWeight::BOLD),
                )
                .child(
                    label()
                        .text("在下方定位已安裝的遊戲資料夾，Griffr 會讀取版本和發行渠道。")
                        .font_size(14.)
                        .color(MUTED),
                ),
        );
    }
    if let Some(name) = &selected {
        list = list.child(
            utility("返回所有遊戲", !m.busy).on_press(move |_| *selected_group.write() = None),
        );
        if let Some(items) = groups.get(name) {
            for target in items {
                let p = target.clone();
                let desc = m
                    .labels
                    .get(target)
                    .cloned()
                    .unwrap_or_else(|| target.display().to_string());
                list = list.child(
                    Button::new()
                        .flat()
                        .width(Size::fill())
                        .height(Size::px(62.))
                        .enabled(!m.busy)
                        .background((40, 43, 47))
                        .on_press(move |_| {
                            *open.write() = false;
                            *options.write() = false;
                            inspect(model, p.clone());
                        })
                        .child(
                            rect()
                                .width(Size::fill())
                                .spacing(3.)
                                .child(label().text(desc).font_size(15.))
                                .child(
                                    label()
                                        .text(target.display().to_string())
                                        .font_size(11.)
                                        .color(MUTED),
                                ),
                        ),
                );
            }
        }
    } else {
        for (name, paths) in groups {
            let n = name.clone();
            let label_text = match name.as_str() {
                "Arknights" => "明日方舟".into(),
                "Endfield" => "明日方舟：終末地".into(),
                _ => name.clone(),
            };
            list = list.child(
                Button::new()
                    .filled()
                    .width(Size::fill())
                    .height(Size::px(76.))
                    .enabled(!m.busy)
                    .background((40, 43, 47))
                    .hover_background((52, 55, 59))
                    .on_press(move |_| {
                        if paths.len() == 1 {
                            *open.write() = false;
                            *options.write() = false;
                            inspect(model, paths[0].clone())
                        } else {
                            *selected_group.write() = Some(n.clone())
                        }
                    })
                    .child(
                        label()
                            .text(label_text)
                            .font_size(19.)
                            .font_weight(FontWeight::BOLD),
                    ),
            );
        }
    }
    rect()
        .width(Size::fill())
        .height(Size::fill())
        .padding((72., 30., 30., 30.))
        .spacing(18.)
        .content(Content::Flex)
        .background((24, 26, 30))
        .color(WHITE)
        .child(
            rect()
                .horizontal()
                .width(Size::fill())
                .content(Content::Flex)
                .child(
                    label()
                        .text(
                            selected
                                .map(|name| match name.as_str() {
                                    "Arknights" => "明日方舟".into(),
                                    "Endfield" => "明日方舟：終末地".into(),
                                    _ => name,
                                })
                                .unwrap_or("所有遊戲".into()),
                        )
                        .font_size(28.)
                        .font_weight(FontWeight::BOLD),
                )
                .child(rect().width(Size::flex(1.)))
                .child(
                    utility("關閉", m.snapshot.is_some() && !m.busy)
                        .on_press(move |_| *open.write() = false),
                ),
        )
        .child(if m.busy {
            label().text("Checking installation…").into_element()
        } else {
            ScrollView::new()
                .height(Size::flex(1.))
                .child(list)
                .into_element()
        })
        .child(if let Some(e) = &m.error {
            label().text(e.clone()).font_size(13.).into_element()
        } else {
            rect().into_element()
        })
        .child(
            rect()
                .horizontal()
                .width(Size::fill())
                .spacing(8.)
                .content(Content::Flex)
                .child(
                    rect().width(Size::flex(1.)).child(
                        Input::new(draft)
                            .expanded()
                            .width(Size::fill())
                            .placeholder("既有遊戲安裝路徑"),
                    ),
                )
                .child(
                    utility("定位", !m.busy && !draft.read().trim().is_empty()).on_press(
                        move |_| {
                            *open.write() = false;
                            inspect(model, PathBuf::from(draft.read().trim()));
                        },
                    ),
                ),
        )
}
fn progress(lane: &LaneView, accent: Rgb) -> impl IntoElement {
    let title = match (lane.lane.scope, lane.lane.phase) {
        (_, ProgressPhase::Verify) => "驗證檔案",
        (_, ProgressPhase::Download) => "下載中",
        (_, ProgressPhase::Extract) => "解壓縮",
        (_, ProgressPhase::Commit) => "寫入檔案",
        (_, ProgressPhase::Patch) => "套用更新",
        _ => "清理",
    };
    let mut row = rect().width(Size::fill()).spacing(4.).child(
        rect()
            .horizontal()
            .width(Size::fill())
            .content(Content::Flex)
            .child(label().text(title).font_size(12.))
            .child(rect().width(Size::flex(1.)))
            .child(label().text(lane.label()).font_size(12.).color(MUTED)),
    );
    if let Some(pct) = lane.percent() {
        row = row.child(
            rect()
                .width(Size::fill())
                .height(Size::px(4.))
                .corner_radius(2.)
                .background((70, 71, 73))
                .child(
                    rect()
                        .width(Size::percent(pct))
                        .height(Size::fill())
                        .corner_radius(2.)
                        .background(accent),
                ),
        );
    }
    if let LaneStatus::Failed(reason) = &lane.status {
        row = row.child(label().text(reason.clone()).font_size(12.));
    }
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rail_groups_installations_not_channels() {
        let a = PathBuf::from("arknights/bili");
        let b = PathBuf::from("arknights/official");
        let e = PathBuf::from("endfield/bili");
        let m = Model {
            paths: vec![a.clone(), b.clone(), e.clone()],
            labels: [
                (a.clone(), "Arknights · CN · Bilibili".into()),
                (b.clone(), "Arknights · CN · Official".into()),
                (e.clone(), "Endfield · CN · Bilibili".into()),
            ]
            .into_iter()
            .collect(),
            ..Model::default()
        };
        let groups = grouped_paths(&m);
        assert_eq!(groups.len(), 2);
        assert_eq!(groups["Arknights"], vec![a, b]);
        assert_eq!(groups["Endfield"], vec![e]);
    }
    #[test]
    fn resize_regions_cover_corners_and_edges() {
        let regions = resize_regions(820., 620.);
        assert_eq!(regions.len(), 8);
        assert!(regions.iter().all(|(_, _, w, h)| *w > 0. && *h > 0.));
        assert_eq!(regions[0].2, 796.);
        assert_eq!(regions[2].3, 596.);
    }
}
