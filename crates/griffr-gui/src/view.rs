use super::chrome::{
    CAPTION_GAP, CAPTION_SIZE, INSET, ROOT_GAP, ROOT_PAD, ROOT_RADIUS, STAGE_RADIUS,
};
use super::{
    ask_operation, cancel_inspection, client, fixture, inspect, perform, Model, NewsState,
    ACTIVE_JOB,
};
use freya::prelude::*;
use freya::winit::window::ResizeDirection;
use griffr_core::{ProgressPhase, ProgressScope};
use griffr_gui::{
    client::{Action, Local, LocalDisplay, Primary, Snapshot},
    presentation::{byte_label, LaneStatus, LaneView},
};
use std::sync::atomic::Ordering;
use std::{collections::BTreeMap, path::PathBuf};

type Rgb = (u8, u8, u8);
const WHITE: Rgb = (250, 250, 250);
const MUTED: Rgb = (200, 203, 208);
const SURFACE_DARK: Rgb = (24, 23, 26);

fn hairline(width: f32) -> Border {
    Border::new()
        .width(width)
        .fill((255, 255, 255, 26))
        .alignment(BorderAlignment::Inner)
}

fn colors(endfield: bool) -> (Rgb, Rgb) {
    if endfield {
        ((253, 252, 0), (254, 253, 77))
    } else {
        ((34, 187, 255), (56, 194, 255))
    }
}
fn pill(text: impl Into<String>, enabled: bool, accent: Rgb, hover: Rgb) -> Button {
    pill_inner(text, enabled, accent, hover, None)
}
fn intent_pill(intent: Primary, accent: Rgb, hover: Rgb) -> Button {
    let glyph = match intent {
        Primary::Launch => Some(PLAY_ICON),
        Primary::PreviewUpdate | Primary::ResumePatch | Primary::ResumeUpdate => {
            Some(DOWNLOAD_ICON)
        }
        _ => None,
    };
    pill_inner(action_text(intent), true, accent, hover, glyph)
}
fn pill_inner(
    text: impl Into<String>,
    enabled: bool,
    accent: Rgb,
    hover: Rgb,
    glyph: Option<&'static [u8]>,
) -> Button {
    let mut content = rect()
        .horizontal()
        .width(Size::fill())
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .spacing(6.);
    if let Some(svg) = glyph {
        content = content.child(
            SvgViewer::new(svg)
                .width(Size::px(24.))
                .height(Size::px(24.))
                .show_loader(false),
        );
    }
    content = content.child(
        rect().width(Size::flex(1.)).center().child(
            label()
                .text(text.into())
                .font_size(16.)
                .font_weight(FontWeight::BOLD),
        ),
    );
    Button::new()
        .filled()
        .width(Size::px(CTA_WIDTH))
        .height(Size::px(CTA_HEIGHT))
        .corner_radius(30.)
        .enabled(enabled)
        .background(if enabled { accent } else { (160, 160, 160) })
        .hover_background(if enabled { hover } else { (160, 160, 160) })
        .color(SURFACE_DARK)
        .child(content)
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
fn concise_identity(local: &Local) -> String {
    format!(
        "{} · {}",
        local.display_channel(),
        local.version.as_deref().unwrap_or("—")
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
#[derive(Clone, Debug, PartialEq, Eq)]
enum Overlay {
    None,
    Library,
    InstallDetails(PathBuf),
    GameActions,
    UpdateInfo,
    Confirmation,
    Settings(SettingsPage, SettingsBack),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsPage {
    Launcher,
    Library,
    About,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SettingsBack {
    Home,
    Library,
}
fn open_settings(mut overlay: State<Overlay>, page: SettingsPage) {
    let back = match &*overlay.read() {
        Overlay::Library => SettingsBack::Library,
        Overlay::Settings(_, back) => *back,
        _ => SettingsBack::Home,
    };
    *overlay.write() = Overlay::Settings(page, back);
}
fn dismiss_overlay(mut overlay: State<Overlay>) {
    let next = if matches!(*overlay.read(), Overlay::Settings(_, SettingsBack::Library)) {
        Overlay::Library
    } else {
        Overlay::None
    };
    *overlay.write() = next;
}

fn game_title(group: &str) -> &str {
    match group {
        "Arknights" => "明日方舟",
        "Endfield" => "明日方舟：終末地",
        other => other,
    }
}
fn group_for(m: &Model) -> Option<String> {
    if let Some(local) = m.checking_local.as_ref().or_else(|| {
        m.snapshot
            .as_ref()
            .filter(|_| m.snapshot_is_current())
            .map(|s| &s.local)
    }) {
        return match local.game.as_deref() {
            Some("endfield") => Some("Endfield".into()),
            Some("arknights") => Some("Arknights".into()),
            _ => None,
        };
    }
    m.selected
        .as_ref()
        .and_then(|p| m.labels.get(p))
        .and_then(|l| l.split_once(" · ").map(|(name, _)| name.to_owned()))
}
fn fallback_fill(endfield: bool) -> LinearGradient {
    let (a, b, c): (Rgb, Rgb, Rgb) = if endfield {
        ((49, 58, 41), (82, 77, 39), (24, 35, 43))
    } else {
        ((20, 43, 62), (37, 75, 88), (27, 34, 53))
    };
    LinearGradient::new()
        .angle(120.)
        .dither(true)
        .stop((a, 0.))
        .stop((b, 46.))
        .stop((c, 100.))
}
fn glass() -> Rect {
    rect()
        .padding(14.)
        .spacing(8.)
        .corner_radius(16.)
        .background((24, 23, 26, 212))
        .backdrop_blur(6.)
        .border(hairline(0.5))
        .shadow((0., 2., 8., 0., (0, 0, 0, 166)))
        .color(WHITE)
}
fn choose_install(mut overlay: State<Overlay>, model: State<Model>, path: PathBuf) {
    *overlay.write() = Overlay::None;
    inspect(model, path);
}
fn choose_group(overlay: State<Overlay>, model: State<Model>, name: String, paths: Vec<PathBuf>) {
    let target = {
        let m = model.read();
        m.last_by_game
            .get(&name)
            .filter(|p| paths.contains(p))
            .cloned()
            .or_else(|| paths.first().cloned())
    };
    if let Some(path) = target {
        choose_install(overlay, model, path);
    }
}

pub(super) fn app() -> impl IntoElement {
    use_init_theme(dark_theme);
    let mut model = use_state(Model::initial);
    let draft = use_state(String::new);
    let startup = use_state(|| {
        let m = model.read();
        if m.preferences.resume_last_game {
            m.preferences
                .last_game
                .as_ref()
                .filter(|p| m.paths.contains(p))
                .cloned()
        } else {
            None
        }
    });
    let overlay = use_state(|| {
        if startup.read().is_some() {
            Overlay::None
        } else {
            Overlay::Library
        }
    });
    // Keep the exact tile's measured window position outside the scroll view so
    // a details popover is not a descendant of its clipped accessibility tree.
    let rail_anchors = use_state(BTreeMap::<PathBuf, f32>::new);
    let launch_target = startup.read().clone();
    use_side_effect_with_deps(&launch_target, move |target| {
        if let Some(path) = target.clone() {
            inspect(model, path);
        }
    });
    let m = model.read().clone();
    let visible_overlay = if m.confirmation.is_some() {
        Overlay::Confirmation
    } else {
        overlay.read().clone()
    };
    let modal_open = matches!(visible_overlay, Overlay::Library | Overlay::Settings(..));
    let popover_open = matches!(
        visible_overlay,
        Overlay::InstallDetails(_) | Overlay::GameActions | Overlay::UpdateInfo
    );
    #[cfg(target_os = "windows")]
    super::MODAL_OPEN.store(modal_open || popover_open, Ordering::Release);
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
    let size = *Platform::get().current_window().root_size.read();
    let mut maximized = use_state(|| false);
    let square = *maximized.read();
    use_side_effect_with_deps(&size, move |_| {
        Platform::get().with_window(Platform::window_id(), move |w| {
            maximized.set(w.is_maximized())
        })
    });

    let mut root = rect()
        .width(Size::fill())
        .height(Size::fill())
        .horizontal()
        .content(Content::Flex)
        .padding(if square { 0. } else { ROOT_PAD })
        .spacing(ROOT_GAP)
        .corner_radius(if square { 0. } else { ROOT_RADIUS })
        // The actual window canvas is transparent; this is the rounded,
        // translucent white shell behind the navigation rail and artwork stage.
        .background(if square {
            (255, 255, 255, 255)
        } else {
            (255, 255, 255, 112)
        })
        .overflow(Overflow::Clip)
        .on_global_key_down(move |e: Event<KeyboardEventData>| {
            if e.key == Key::Named(NamedKey::Escape) {
                if model.read().confirmation.is_some() && !model.read().busy {
                    model.write().confirmation = None;
                } else {
                    dismiss_overlay(overlay);
                }
            } else if e.key == Key::Named(NamedKey::F2) && !model.read().busy {
                model.write().confirmation = None;
                open_settings(overlay, SettingsPage::Launcher);
            } else if e.key == Key::Named(NamedKey::F5)
                && !model.read().busy
                && matches!(*overlay.read(), Overlay::None)
                && model.read().confirmation.is_none()
            {
                let path = model.read().selected.clone();
                if let Some(path) = path {
                    choose_install(overlay, model, path);
                }
            }
        })
        .child(game_rail(
            &m,
            model,
            overlay,
            &visible_overlay,
            rail_anchors,
        ))
        .child(
            rect()
                .width(Size::flex(1.))
                .height(Size::fill())
                .corner_radius(if square { 0. } else { STAGE_RADIUS })
                .overflow(Overflow::Clip)
                .child(home(&m, model, overlay, &visible_overlay, size.width)),
        )
        .child(
            rect()
                .position(
                    Position::new_global()
                        .top(ROOT_PAD)
                        .left(ROOT_PAD + RAIL_WIDTH + ROOT_GAP),
                )
                .width(Size::px(
                    (size.width
                        - (ROOT_PAD + RAIL_WIDTH + ROOT_GAP)
                        - (INSET + 4. * CAPTION_SIZE + 3. * CAPTION_GAP + 8.))
                        .max(0.),
                ))
                .height(Size::px(INSET - ROOT_PAD + CAPTION_SIZE))
                .layer(10)
                .window_drag(),
        )
        .child(window_controls(
            size.width,
            *maximized.read(),
            !m.busy,
            !modal_open && !popover_open,
            m.confirmation.is_none(),
            overlay,
        ));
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
    if popover_open {
        root = root.child(
            rect()
                .position(Position::new_global().top(0.).left(0.))
                .width(Size::window_percent(100.))
                .height(Size::window_percent(100.))
                .layer(33)
                .on_press(move |_| dismiss_overlay(overlay)),
        );
    }
    if !m.removed_entries.is_empty() && matches!(visible_overlay, Overlay::None) {
        root = root.child(
            rect()
                .position(Position::new_global().top(70.).right(30.))
                .width(Size::px(340.))
                .layer(43)
                .child(undo_toast(&m, model)),
        );
    }
    match visible_overlay {
        Overlay::Library => {
            let width = (size.width - 132.).clamp(580., 760.);
            let rows = grouped_paths(&m).len().div_ceil(2).max(1);
            let height = (198. + rows as f32 * 160.).min(size.height - 90.).max(320.);
            root = root.child(modal_backdrop(overlay)).child(
                modal_frame(size.width, size.height, width, height)
                    .child(library_dialog(&m, model, overlay)),
            );
        }
        Overlay::InstallDetails(path) => {
            if let Some(install) = rail_installs(&m).into_iter().find(|i| i.path == path) {
                if let Some(top) = rail_anchors.read().get(&path).copied() {
                    let pad = if square { 0. } else { ROOT_PAD };
                    root = root.child(
                        rect()
                            .position(
                                Position::new_global()
                                    .left(pad + RAIL_WIDTH + ROOT_GAP)
                                    .top(
                                        (top - 20.).clamp(pad, (size.height - 160. - pad).max(pad)),
                                    ),
                            )
                            .layer(Layer::OverlayLevel(2))
                            .child(install_popover(&m, overlay, &install, ACTION_ROW_WIDTH)),
                    );
                }
            }
        }
        Overlay::Settings(page, _) => {
            let width = (size.width - 100.).clamp(660., 780.);
            let height = (size.height - 140.).clamp(410., 440.);
            root = root.child(modal_backdrop(overlay)).child(
                modal_frame(size.width, size.height, width, height)
                    .child(settings_dialog(&m, model, overlay, draft, page)),
            );
        }
        _ => {}
    }
    root
}

fn news_card(m: &Model, mut model: State<Model>, width: f32, accent: Rgb) -> Element {
    let panel = rect()
        .width(Size::px(width))
        .height(Size::px(146.))
        .corner_radius(16.)
        .border(hairline(0.5))
        .background((24, 23, 26, 230))
        .overflow(Overflow::Clip)
        .shadow((0., 2., 8., 0., (0, 0, 0, 166)));

    let sections = match &m.news {
        NewsState::Ready(sections) => sections
            .iter()
            .filter(|section| !section.items.is_empty())
            .take(3)
            .collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    let active_tab = if sections.is_empty() {
        0
    } else {
        m.news_tab.min(sections.len() - 1)
    };

    let mut tabs = rect()
        .horizontal()
        .width(Size::fill())
        .height(Size::px(40.))
        .padding((0., 9.))
        .spacing(4.)
        .cross_align(Alignment::Center)
        .background((24, 23, 26, 230));
    if sections.is_empty() {
        tabs = tabs.child(
            label()
                .text("官方公告")
                .font_size(13.)
                .font_weight(FontWeight::BOLD)
                .color(WHITE),
        );
    } else {
        for (index, section) in sections.iter().enumerate() {
            let selected = index == active_tab;
            let tab_label = label()
                .text(section.tab_name.clone())
                .max_lines(1)
                .font_size(13.)
                .font_weight(FontWeight::BOLD)
                .color(if selected { WHITE } else { (140, 140, 140) });
            tabs = tabs.child(
                Button::new()
                    .flat()
                    .height(Size::px(26.))
                    .padding((0., 7.))
                    .corner_radius(4.)
                    .background(if selected {
                        (accent.0, accent.1, accent.2, 70)
                    } else {
                        (255, 255, 255, 0)
                    })
                    .hover_background((255, 255, 255, 20))
                    .child(tab_label)
                    .on_press(move |_| model.write().news_tab = index),
            );
        }
    }

    let mut list = rect()
        .width(Size::fill())
        .height(Size::fill())
        .padding((4., 6.))
        .spacing(2.)
        .background((24, 23, 26, 200));
    match &m.news {
        NewsState::Loading => {
            list = list.child(
                rect().height(Size::fill()).center().child(
                    label()
                        .text("正在載入官方公告…")
                        .font_size(12.)
                        .color(MUTED),
                ),
            );
        }
        NewsState::Unavailable(reason) => {
            list = list.child(
                rect().height(Size::fill()).padding(8.).child(
                    label()
                        .text(format!("官方公告暫時無法取得 · {reason}"))
                        .font_size(12.)
                        .color(MUTED)
                        .max_lines(3),
                ),
            );
        }
        NewsState::Idle => {
            list = list.child(
                rect().height(Size::fill()).center().child(
                    label()
                        .text("選擇遊戲後顯示官方公告")
                        .font_size(12.)
                        .color(MUTED),
                ),
            );
        }
        NewsState::Ready(_) if sections.is_empty() => {
            list = list.child(
                rect()
                    .height(Size::fill())
                    .center()
                    .child(label().text("目前沒有官方公告").font_size(12.).color(MUTED)),
            );
        }
        NewsState::Ready(_) => {
            let tab = &sections[active_tab];
            for item in tab.items.iter().take(3) {
                let text = item.text.clone();
                let meta = rect()
                    .width(Size::fill())
                    .horizontal()
                    .content(Content::Flex)
                    .cross_align(Alignment::Center)
                    .padding((0., 8.))
                    .spacing(8.)
                    .child(
                        rect().width(Size::flex(1.)).overflow(Overflow::Clip).child(
                            label()
                                .width(Size::fill())
                                .text(text)
                                .text_overflow(TextOverflow::Ellipsis)
                                .font_size(13.)
                                .color(WHITE)
                                .max_lines(1),
                        ),
                    )
                    .child(
                        label()
                            .text(item.date_label.clone().unwrap_or_default())
                            .font_size(11.)
                            .color((160, 160, 160))
                            .width(Size::px(76.)),
                    );
                #[cfg(target_os = "windows")]
                if let Some(url) = item.url.clone() {
                    list = list.child(
                        Button::new()
                            .flat()
                            .width(Size::fill())
                            .height(Size::px(30.))
                            .padding(0.)
                            .corner_radius(4.)
                            .background((255, 255, 255, 0))
                            .hover_background((255, 255, 255, 24))
                            .child(meta)
                            .on_press(move |_| super::native_windows::open_external_url(&url)),
                    );
                    continue;
                }
                list = list.child(meta.height(Size::px(30.)));
            }
        }
    }
    panel.child(tabs).child(list).into_element()
}

fn status_width(width: f32) -> f32 {
    let stage = width - 2. * ROOT_PAD - ROOT_GAP - RAIL_WIDTH;
    (stage - FOOTER_LEFT - FOOTER_RIGHT - 16. - CONFIRMATION_WIDTH).clamp(220., 365.)
}
fn home(
    m: &Model,
    mut model: State<Model>,
    mut overlay: State<Overlay>,
    visible: &Overlay,
    width: f32,
) -> impl IntoElement {
    let modal_open = matches!(visible, Overlay::Library | Overlay::Settings(..));
    let channel_open = matches!(visible, Overlay::InstallDetails(_));
    let info_open = matches!(visible, Overlay::UpdateInfo);
    let actions_open = matches!(visible, Overlay::GameActions);
    let group = group_for(m).unwrap_or_default();
    let title = match group.as_str() {
        "" => "遊戲啟動器",
        "Endfield" => "終末地",
        name => game_title(name),
    };
    let current = m.snapshot_is_current();
    let own_backdrop = m
        .snapshot
        .as_ref()
        .and_then(|s| m.media.get(&s.local.path))
        .cloned();
    let has_backdrop = own_backdrop.is_some();
    let awaiting = m
        .snapshot
        .as_ref()
        .is_some_and(|s| !m.media_checked.contains(&s.local.path));
    let backdrop = own_backdrop.or_else(|| {
        (awaiting || m.busy || m.checking)
            .then(|| m.previous_media.clone())
            .flatten()
    });
    let mut screen = rect()
        .width(Size::fill())
        .height(Size::fill())
        .background(fallback_fill(group == "Endfield"));
    let visible_art = backdrop.is_some();
    if let Some(img) = backdrop {
        screen = screen.child(
            ImageViewer::new(img)
                .width(Size::fill())
                .height(Size::fill())
                .position(Position::new_absolute().top(0.).left(0.))
                .aspect_ratio(AspectRatio::Max)
                .image_cover(ImageCover::Center)
                .loading_placeholder(
                    rect()
                        .width(Size::fill())
                        .height(Size::fill())
                        .background(fallback_fill(group == "Endfield")),
                ),
        );
    }
    // Subtle translucent bottom scrim so floating controls stay legible over bright art
    // without introducing an opaque bottom bar.
    screen = screen.child(
        rect()
            .position(Position::new_absolute().bottom(0.).left(0.))
            .width(Size::fill())
            .height(Size::px(180.))
            .background(
                LinearGradient::new()
                    .angle(0.)
                    .stop(((24, 23, 26, 0), 0.))
                    .stop(((24, 23, 26, 56), 55.))
                    .stop(((24, 23, 26, 132), 100.)),
            ),
    );
    if !visible_art {
        screen = screen.child(
            rect()
                .position(Position::new_absolute().top(45.).left(38.))
                .spacing(4.)
                .maybe_child((group == "Endfield").then(|| {
                    label()
                        .text("明日方舟")
                        .font_size(13.)
                        .font_weight(FontWeight::BOLD)
                        .color(WHITE)
                }))
                .child(
                    label()
                        .text(title.to_owned())
                        .font_size(if group == "Endfield" { 44. } else { 34. })
                        .font_weight(FontWeight::BOLD)
                        .color(WHITE),
                )
                .child(
                    label()
                        .text(match group.as_str() {
                            "Arknights" => "ARKNIGHTS",
                            "Endfield" => "ARKNIGHTS: ENDFIELD",
                            _ => "GRIFFR",
                        })
                        .font_size(11.)
                        .font_weight(FontWeight::BOLD)
                        .color(MUTED),
                )
                .child(
                    label()
                        .text(if m.checking && !current {
                            "正在切換遊戲…"
                        } else if !has_backdrop && awaiting {
                            "正在載入背景…"
                        } else if !has_backdrop && !group.is_empty() {
                            "目前無可用的官方背景"
                        } else {
                            ""
                        })
                        .font_size(12.)
                        .color(MUTED),
                ),
        );
    }
    if fixture() {
        screen = screen.child(
            rect()
                .position(Position::new_absolute().top(166.).left(38.))
                .padding(4.)
                .corner_radius(3.)
                .background((10, 12, 14))
                .child(label().text("TEST FIXTURE").font_size(10.).color(WHITE)),
        );
    }
    let left_width = status_width(width);
    let selected = m.selected.clone();
    let identity = m
        .snapshot
        .as_ref()
        .filter(|_| current)
        .map(|s| {
            if m.preferences.show_version {
                concise_identity(&s.local)
            } else {
                s.local.display_channel()
            }
        })
        .or_else(|| {
            m.checking_local.as_ref().map(|l| {
                if m.preferences.show_version {
                    concise_identity(l)
                } else {
                    l.display_channel()
                }
            })
        })
        .or_else(|| selected.as_ref().and_then(|p| m.labels.get(p)).cloned())
        .unwrap_or_else(|| "尚未選擇遊戲".into());
    let primary = m.snapshot.as_ref().map(Snapshot::primary);
    let status = if m.busy {
        m.running.map(action_status).unwrap_or("正在檢查安裝")
    } else if m.checking {
        "正在檢查安裝"
    } else if !current && selected.is_some() {
        "無法讀取遊戲"
    } else {
        match primary {
            Some(Primary::Launch) => "已就緒",
            Some(Primary::PreviewUpdate) => "有新版本",
            Some(Primary::ResumePatch | Primary::ResumeUpdate) => "上次更新未完成",
            Some(Primary::ResumeRepair) => "上次修復未完成",
            Some(Primary::Blocked) => "需要檢查",
            Some(Primary::Retry) => "需要重新檢查",
            None => "選擇已安裝的遊戲",
        }
    };
    let status_description = if let Some(e) = &m.error {
        e.chars().take(150).collect::<String>()
    } else if let Some((issues, repaired)) = m.integrity {
        if repaired {
            format!("修復完成；剩餘 {issues} 個問題")
        } else {
            format!("檔案驗證：{issues} 個問題")
        }
    } else if let Some(s) = m.snapshot.as_ref().filter(|_| current) {
        if primary == Some(Primary::Blocked) {
            s.preflight
                .as_ref()
                .err()
                .cloned()
                .or_else(|| {
                    s.launch_state.as_ref().map(|v| {
                        format!(
                            "安裝交易需要處理{}",
                            v.pending_target
                                .as_ref()
                                .map(|x| format!("（目標版本 {x}）"))
                                .unwrap_or_default()
                        )
                    })
                })
                .unwrap_or("請先檢查遊戲完整性".into())
        } else if let Ok(remote) = &s.update {
            if primary == Some(Primary::PreviewUpdate) {
                format!("可更新至 {}", remote.version)
            } else {
                "已核對發行渠道版本".into()
            }
        } else if primary == Some(Primary::Launch) {
            "無法查詢線上版本，仍可啟動本機遊戲".into()
        } else {
            "請先處理目前狀態".into()
        }
    } else if m.checking {
        if m.checking_local.is_none() {
            "正在讀取本機安裝資訊。".into()
        } else if m.launch_checked && !m.update_checked {
            "本機檢查完成，正在查詢發行版本。".into()
        } else if m.update_checked && !m.launch_checked {
            "發行資訊已讀取，正在檢查啟動條件。".into()
        } else {
            "同步檢查啟動條件與發行版本，未變更檔案。".into()
        }
    } else if m.busy {
        "正在處理所選的遊戲操作。".into()
    } else {
        "遊戲庫僅包含你已加入的安裝。".into()
    };
    let failed_lane = m
        .lanes
        .iter()
        .any(|lane| matches!(lane.status, LaneStatus::Failed(_)));
    let status_needed = m.busy
        || m.checking
        || m.error.is_some()
        || m.integrity.is_some()
        || failed_lane
        || (selected.is_some()
            && (!current
                || primary != Some(Primary::Launch)
                || m.snapshot.as_ref().is_some_and(|s| s.update.is_err())));

    let mut status_card = glass()
        .width(Size::px(ACTION_ROW_WIDTH))
        .padding((10., 12.))
        .spacing(4.)
        .child(
            label()
                .text(status)
                .font_size(13.)
                .font_weight(FontWeight::BOLD)
                .color(WHITE),
        )
        .child(
            label()
                .text(status_description)
                .font_size(12.)
                .color(MUTED)
                .max_lines(3),
        );

    let (accent, hover) = colors(group == "Endfield");
    // Progress belongs to the selected installation, even while its CTA is disabled.
    if info_open && (m.busy || failed_lane) {
        let mut lanes = rect().width(Size::fill()).spacing(6.);
        for lane in &m.lanes {
            lanes = lanes.child(progress(lane, accent));
        }
        if !m.lanes.is_empty() {
            status_card = status_card.child(
                ScrollView::new()
                    .height(Size::px((m.lanes.len() as f32 * 44.).min(144.)))
                    .child(lanes),
            );
        }
    }
    // The official footer ends both the news and primary action on the
    // same baseline. Do not place status or server controls under the news.
    // It remains mounted below the independent right-side overlays.
    screen = screen.child(
        rect()
            .position(
                Position::new_absolute()
                    .bottom(FOOTER_BOTTOM)
                    .left(FOOTER_LEFT),
            )
            .child(news_card(m, model, left_width, accent)),
    );
    let action_area = rect()
        .position(
            Position::new_absolute()
                .bottom(FOOTER_BOTTOM)
                .right(FOOTER_RIGHT),
        )
        .spacing(9.)
        .cross_align(Alignment::End);
    let mut area = if actions_open || info_open {
        action_area.layer(35)
    } else {
        action_area
    };
    if info_open {
        area = area.child(status_card);
    }
    if let Some(confirm) = &m.confirmation {
        let action = confirm.action;
        let mut box_ = glass().width(Size::px(CONFIRMATION_WIDTH)).child(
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
            box_ = box_
                .child(
                    label()
                        .text(format!("{} → {}", plan.from_version, plan.target_version))
                        .font_size(14.),
                )
                .child(
                    rect()
                        .horizontal()
                        .spacing(20.)
                        .child(metric(
                            "下載大小",
                            plan.declared_transfer_bytes
                                .map(byte_label)
                                .unwrap_or("未確定".into()),
                        ))
                        .child(metric(
                            "可用空間",
                            plan.available_install_bytes
                                .map(byte_label)
                                .unwrap_or("未確定".into()),
                        )),
                )
                .child(
                    label()
                        .text("確認後才會修改遊戲檔案。")
                        .font_size(12.)
                        .color(MUTED),
                );
        } else {
            box_ = box_.child(
                label()
                    .text("將修改現有遊戲檔案。取消不會變更檔案。")
                    .font_size(13.)
                    .color(MUTED),
            );
        }
        area = area.child(box_).child(
            rect()
                .horizontal()
                .spacing(8.)
                .child(
                    utility("取消", !m.busy && !modal_open)
                        .on_press(move |_| model.write().confirmation = None),
                )
                .child(
                    pill("確認", !m.busy && !modal_open, accent, hover)
                        .on_press(move |_| perform(model, action)),
                ),
        );
    } else {
        let btn = if modal_open || channel_open || actions_open || info_open {
            pill(
                if current {
                    primary.map(action_text).unwrap_or("選擇遊戲")
                } else {
                    "選擇遊戲"
                },
                false,
                accent,
                hover,
            )
        } else if m.busy || m.checking {
            pill(status, false, accent, hover)
        } else if !current {
            if let Some(path) = selected {
                pill("重新檢查", true, accent, hover)
                    .on_press(move |_| choose_install(overlay, model, path.clone()))
            } else {
                pill("選擇遊戲", true, accent, hover)
                    .on_press(move |_| *overlay.write() = Overlay::Library)
            }
        } else {
            match primary.unwrap_or(Primary::Retry) {
                Primary::Launch => intent_pill(Primary::Launch, accent, hover)
                    .on_press(move |_| perform(model, Action::Launch)),
                Primary::PreviewUpdate => intent_pill(Primary::PreviewUpdate, accent, hover)
                    .on_press(move |_| perform(model, Action::UpdatePreview)),
                Primary::ResumePatch => intent_pill(Primary::ResumePatch, accent, hover)
                    .on_press(move |_| ask_operation(model, Action::Recover)),
                Primary::ResumeUpdate => intent_pill(Primary::ResumeUpdate, accent, hover)
                    .on_press(move |_| ask_operation(model, Action::Update)),
                Primary::ResumeRepair => intent_pill(Primary::ResumeRepair, accent, hover)
                    .on_press(move |_| ask_operation(model, Action::Repair)),
                Primary::Retry => pill("重新檢查", true, accent, hover).on_press(move |_| {
                    if let Some(path) = model.read().selected.clone() {
                        choose_install(overlay, model, path)
                    }
                }),
                Primary::Blocked => pill("查看原因", true, accent, hover)
                    .on_press(move |_| *overlay.write() = Overlay::GameActions),
            }
        };
        if matches!(visible, Overlay::GameActions) && current && !m.busy {
            let s = m.snapshot.as_ref().unwrap();
            let path = s.local.path.clone();
            let repair = matches!(
                primary,
                Some(Primary::Launch | Primary::PreviewUpdate | Primary::ResumeRepair)
            );
            let mut menu = glass()
                .width(Size::px(220.))
                .padding(10.)
                .spacing(3.)
                .background((24, 23, 26, 255))
                .backdrop_blur(0.)
                .child(
                    label()
                        .text("管理遊戲")
                        .font_size(16.)
                        .font_weight(FontWeight::BOLD),
                )
                .child(
                    menu_item("重新整理（F5）", true)
                        .on_press(move |_| choose_install(overlay, model, path.clone())),
                )
                .child(menu_item("驗證檔案", true).on_press(move |_| {
                    *overlay.write() = Overlay::None;
                    perform(model, Action::Verify)
                }))
                .child(menu_item("修復檔案", repair).on_press(move |_| {
                    *overlay.write() = Overlay::None;
                    ask_operation(model, Action::Repair)
                }))
                .child(
                    menu_item("安裝位置與遊戲庫", true)
                        .on_press(move |_| open_settings(overlay, SettingsPage::Library)),
                );
            if let Err(e) = &s.preflight {
                menu = menu.child(
                    label()
                        .text(e.chars().take(100).collect::<String>())
                        .font_size(11.)
                        .color(MUTED),
                );
            }
            if let Some(state) = s
                .launch_state
                .as_ref()
                .filter(|state| state.recovery == griffr_core::LaunchRecovery::NeedsAttention)
            {
                menu = menu.child(
                    label()
                        .text(format!(
                            "安裝交易需要處理{}",
                            state
                                .pending_target
                                .as_ref()
                                .map(|v| format!("（目標版本 {v}）"))
                                .unwrap_or_default()
                        ))
                        .font_size(12.)
                        .color(MUTED),
                );
            }
            // Anchor above the actual gear trigger, not the right edge of the CTA
            // or the top of the channel picker.
            screen = screen.child(
                rect()
                    .position(
                        Position::new_absolute()
                            .bottom(FOOTER_BOTTOM + CTA_HEIGHT + 8.)
                            .right(FOOTER_RIGHT + ACTION_ROW_WIDTH - 220.),
                    )
                    .layer(Layer::OverlayLevel(2))
                    .child(menu),
            );
        }
        if m.selected.is_some() {
            area = area.child(
                rect()
                    .horizontal()
                    .cross_align(Alignment::Center)
                    .spacing(8.)
                    .background((24, 23, 26, 214))
                    .corner_radius(20.)
                    .padding((0., 2., 0., 14.))
                    .child(
                        label()
                            .text(identity)
                            .max_lines(1)
                            .font_size(13.)
                            .color(WHITE),
                    )
                    .child(
                        TooltipContainer::new(Tooltip::new_text("更新與下載資訊")).child(
                            Button::new()
                                .flat()
                                .width(Size::px(36.))
                                .height(Size::px(36.))
                                .padding(0.)
                                .corner_radius(18.)
                                .background(if info_open || status_needed {
                                    accent
                                } else {
                                    (214, 218, 224)
                                })
                                .hover_background(WHITE)
                                .enabled(!modal_open && !actions_open && !channel_open)
                                .child(centered_glyph(icon_sized(
                                    DOWNLOAD_ICON,
                                    "更新與下載資訊",
                                    20.,
                                )))
                                .on_press(move |_| {
                                    *overlay.write() = if info_open {
                                        Overlay::None
                                    } else {
                                        Overlay::UpdateInfo
                                    };
                                }),
                        ),
                    ),
            );
        }
        area = area.child(
            rect()
                .horizontal()
                .spacing(12.)
                .cross_align(Alignment::Center)
                .child(
                    TooltipContainer::new(Tooltip::new_text(if actions_open {
                        "關閉遊戲設定"
                    } else {
                        "遊戲設定"
                    }))
                    .child(
                        rect()
                            .width(Size::px(MENU_DIAMETER))
                            .height(Size::px(MENU_DIAMETER))
                            .corner_radius(MENU_DIAMETER / 2.)
                            .border(hairline(0.5))
                            .shadow((0., 2., 6., 0., (0, 0, 0, 140)))
                            .overflow(Overflow::Clip)
                            .child(
                                Button::new()
                                    .filled()
                                    .width(Size::fill())
                                    .height(Size::fill())
                                    .padding(0.)
                                    .corner_radius(MENU_DIAMETER / 2.)
                                    .background((24, 23, 26, 199))
                                    .hover_background((52, 50, 56, 224))
                                    .enabled(
                                        current
                                            && !m.busy
                                            && !modal_open
                                            && !channel_open
                                            && !info_open,
                                    )
                                    .child(centered_glyph(if actions_open {
                                        icon_sized(CLOSE_ICON, "關閉遊戲設定", 24.)
                                    } else {
                                        // 18 logical optical width of the 14/24 menu glyph.
                                        icon_sized(MENU_ICON, "遊戲設定", MENU_GLYPH_BOX)
                                    }))
                                    .on_press(move |_| {
                                        let was = matches!(*overlay.read(), Overlay::GameActions);
                                        *overlay.write() = if was {
                                            Overlay::None
                                        } else {
                                            Overlay::GameActions
                                        };
                                    }),
                            ),
                    ),
                )
                .child(
                    rect()
                        .corner_radius(30.)
                        .shadow((0., 3., 10., 0., (0, 0, 0, 140)))
                        .child(btn),
                ),
        );
    }
    screen = screen.child(area);

    screen
}
const RAIL_WIDTH: f32 = 88.;
/// Official footer insets inside the stage: pl40 / pr60 / pb40, CTA 220x60.
const FOOTER_LEFT: f32 = 40.;
const FOOTER_RIGHT: f32 = 60.;
const FOOTER_BOTTOM: f32 = 40.;
const CTA_WIDTH: f32 = 220.;
const CTA_HEIGHT: f32 = 60.;
const MENU_DIAMETER: f32 = 52.;
const MENU_GLYPH_BOX: f32 = 18. * 24. / 14.;
const ACTION_ROW_WIDTH: f32 = MENU_DIAMETER + 12. + CTA_WIDTH;
const CONFIRMATION_WIDTH: f32 = 310.;
const MIN_ICON: &[u8] = include_bytes!("../assets/chrome/minimize.svg");
const MAX_ICON: &[u8] = include_bytes!("../assets/chrome/maximize.svg");
const RESTORE_ICON: &[u8] = include_bytes!("../assets/chrome/restore.svg");
const CLOSE_ICON: &[u8] = include_bytes!("../assets/chrome/close.svg");
const LIBRARY_ICON: &[u8] = include_bytes!("../assets/chrome/library.svg");
const SETTINGS_ICON: &[u8] = include_bytes!("../assets/chrome/settings.svg");
const MENU_ICON: &[u8] = include_bytes!("../assets/chrome/menu.svg");
const PLAY_ICON: &[u8] = include_bytes!("../assets/chrome/play.svg");
const DOWNLOAD_ICON: &[u8] = include_bytes!("../assets/chrome/download.svg");
const AK_FALLBACK: &[u8] = include_bytes!("../assets/chrome/ak-fallback.svg");
const EF_FALLBACK: &[u8] = include_bytes!("../assets/chrome/ef-fallback.svg");
const UNKNOWN_FALLBACK: &[u8] = include_bytes!("../assets/chrome/unknown-fallback.svg");
fn icon(data: &'static [u8], name: &'static str) -> SvgViewer {
    icon_sized(data, name, 19.)
}
fn icon_sized(data: &'static [u8], name: &'static str, px: f32) -> SvgViewer {
    SvgViewer::new(data)
        .width(Size::px(px))
        .height(Size::px(px))
        .show_loader(false)
        .a11y_alt(name)
}
/// Centers a glyph in a zero-padding box so it never inherits button padding.
fn centered_glyph(glyph: SvgViewer) -> Rect {
    rect()
        .width(Size::fill())
        .height(Size::fill())
        .center()
        .child(glyph)
}
fn chrome_button(
    data: &'static [u8],
    name: &'static str,
    glyph_px: f32,
    enabled: bool,
    close: bool,
    on_press: impl FnMut(Event<PressEventData>) + 'static,
) -> Rect {
    rect()
        .width(Size::px(CAPTION_SIZE))
        .height(Size::px(CAPTION_SIZE))
        .corner_radius(CAPTION_SIZE / 2.)
        .border(hairline(0.5))
        .shadow((0., 2., 6., 0., (0, 0, 0, 140)))
        .overflow(Overflow::Clip)
        .child(
            Button::new()
                .filled()
                .width(Size::fill())
                .height(Size::fill())
                .corner_radius(CAPTION_SIZE / 2.)
                .background((24, 23, 26, 242))
                .hover_background(if close { (190, 43, 54) } else { (58, 56, 62) })
                .padding(0.)
                .enabled(enabled)
                // The semantic glyph frame is stable even when the SVG's
                // raster/accessibility node is rebuilt after a window resize.
                .child(
                    centered_glyph(icon_sized(data, name, glyph_px))
                        .a11y_role(AccessibilityRole::Image)
                        .a11y_alt(name),
                )
                .on_press(on_press),
        )
}
fn window_controls(
    window_width: f32,
    maximized: bool,
    close_enabled: bool,
    caption_enabled: bool,
    settings_allowed: bool,
    overlay: State<Overlay>,
) -> impl IntoElement {
    rect()
        // Freya 0.5.4 does not refresh accessibility bounds for layout-only
        // changes. Recreate only this right-anchored subtree when its
        // logical x position changes, keeping the semantic nodes otherwise.
        .key(("launcher-window-controls", window_width.to_bits()))
        .position(Position::new_global().top(INSET).right(INSET))
        .layer(30)
        .horizontal()
        .spacing(CAPTION_GAP)
        .child(
            TooltipContainer::new(Tooltip::new_text("啟動器設定（F2）")).child(chrome_button(
                SETTINGS_ICON,
                "啟動器設定",
                16.,
                caption_enabled && close_enabled && settings_allowed,
                false,
                move |_| open_settings(overlay, SettingsPage::Launcher),
            )),
        )
        .child(
            TooltipContainer::new(Tooltip::new_text("最小化")).child(chrome_button(
                MIN_ICON,
                "最小化",
                14.,
                caption_enabled,
                false,
                |_| Platform::get().with_window(Platform::window_id(), |w| w.set_minimized(true)),
            )),
        )
        .child(
            TooltipContainer::new(Tooltip::new_text(if maximized {
                "還原"
            } else {
                "最大化"
            }))
            .child(chrome_button(
                if maximized { RESTORE_ICON } else { MAX_ICON },
                if maximized { "還原" } else { "最大化" },
                16.,
                caption_enabled,
                false,
                |_| {
                    Platform::get().with_window(Platform::window_id(), |w| {
                        w.set_maximized(!w.is_maximized())
                    })
                },
            )),
        )
        .child(
            TooltipContainer::new(Tooltip::new_text("關閉")).child(chrome_button(
                CLOSE_ICON,
                "關閉",
                24.,
                close_enabled && caption_enabled,
                true,
                |_| {
                    // Freya programmatic close bypasses its native on_close hook.
                    if !ACTIVE_JOB.load(Ordering::Acquire) {
                        cancel_inspection();
                        Platform::get().close_window(Platform::window_id());
                    }
                },
            )),
        )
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
fn game_icon(m: &Model, name: &str, px: f32) -> Element {
    let (key, fallback, accent) = match name {
        "Arknights" => ("arknights", AK_FALLBACK, (35, 186, 239)),
        "Endfield" => ("endfield", EF_FALLBACK, (246, 207, 84)),
        _ => ("", UNKNOWN_FALLBACK, (180, 184, 190)),
    };
    let frame = rect()
        .width(Size::px(px))
        .height(Size::px(px))
        .corner_radius(8.)
        .overflow(Overflow::Clip)
        .a11y_role(AccessibilityRole::Image)
        .a11y_alt(game_title(name).to_owned())
        .center();
    if let Some(path) = m.icons.get(key) {
        frame
            .child(
                ImageViewer::new(path.clone())
                    .width(Size::fill())
                    .height(Size::fill())
                    .image_cover(ImageCover::Center)
                    .a11y_alt(game_title(name).to_owned()),
            )
            .into_element()
    } else {
        frame
            .background(accent)
            .child(
                SvgViewer::new(fallback)
                    .width(Size::px(px * 0.60))
                    .height(Size::px(px * 0.60))
                    .show_loader(false)
                    .a11y_alt(game_title(name).to_owned()),
            )
            .into_element()
    }
}
// Publisher identification is derived from the existing canonical channel
// display. Never infer a publisher from the installation directory name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PublisherBadge {
    Bilibili,
    Gryphline,
    Hypergryph,
    Yostar,
    Epic,
    GooglePlay,
    Unknown,
}
impl PublisherBadge {
    fn from_channel(channel: &str) -> Self {
        match channel.split_once(" · ") {
            Some((_, "Bilibili")) => Self::Bilibili,
            Some(("Global", "Official")) => Self::Gryphline,
            Some(("CN", "Official")) => Self::Hypergryph,
            Some((_, "YoStar" | "Yostar")) => Self::Yostar,
            Some((_, "Epic")) => Self::Epic,
            Some((_, "Google Play")) => Self::GooglePlay,
            _ => Self::Unknown,
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Bilibili => "Bilibili",
            Self::Gryphline => "Gryphline",
            Self::Hypergryph => "Hypergryph",
            Self::Yostar => "Yostar",
            Self::Epic => "Epic",
            Self::GooglePlay => "Google Play",
            Self::Unknown => "未知渠道",
        }
    }
    fn image(self) -> Option<&'static [u8]> {
        match self {
            Self::Bilibili => Some(include_bytes!("../assets/publishers/bilibili.png")),
            Self::Gryphline => Some(include_bytes!("../assets/publishers/gryphline.png")),
            Self::Hypergryph => Some(include_bytes!("../assets/publishers/hypergryph.png")),
            Self::Yostar => Some(include_bytes!("../assets/publishers/yostar.png")),
            _ => None,
        }
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
struct RailInstall {
    path: PathBuf,
    game: String,
    channel: String,
    badge: PublisherBadge,
}
fn rail_installs(m: &Model) -> Vec<RailInstall> {
    grouped_paths(m)
        .into_iter()
        .flat_map(|(game, paths)| {
            paths.into_iter().map(move |path| {
                let channel = m
                    .labels
                    .get(&path)
                    .and_then(|label| label.split_once(" · ").map(|(_, channel)| channel))
                    .unwrap_or("未辨識的渠道")
                    .to_owned();
                RailInstall {
                    path,
                    game: game.clone(),
                    badge: PublisherBadge::from_channel(&channel),
                    channel,
                }
            })
        })
        .collect()
}
fn channel_caption(install: &RailInstall) -> String {
    if install.badge == PublisherBadge::Unknown {
        return install.channel.clone();
    }
    match install.channel.split_once(" · ") {
        Some((region, _)) => format!("{region} · {}", install.badge.name()),
        None => install.badge.name().into(),
    }
}
fn channel_badge(install: &RailInstall) -> Element {
    let badge = install.badge;
    let region = install
        .channel
        .split_once(" · ")
        .map(|(region, _)| region)
        .unwrap_or("");
    let accessible_name = if region.is_empty() {
        badge.name().to_owned()
    } else {
        format!("{region} {}", badge.name())
    };
    let bg = if badge == PublisherBadge::Hypergryph {
        (22, 22, 24)
    } else {
        (250, 250, 250)
    };
    let frame = rect()
        .position(Position::new_absolute().right(0.).bottom(0.))
        .layer(2)
        .width(Size::px(19.))
        .height(Size::px(19.))
        .corner_radius(5.)
        .border(
            Border::new()
                .width(1.)
                .fill((0, 0, 0, 65))
                .alignment(BorderAlignment::Inner),
        )
        .background(bg)
        .center();
    if let Some(bytes) = badge.image() {
        frame
            .child(
                ImageViewer::new((badge.name(), bytes))
                    .width(Size::px(15.))
                    .height(Size::px(15.))
                    .image_cover(ImageCover::Center)
                    .a11y_alt(accessible_name),
            )
            .into_element()
    } else {
        let text = match badge {
            PublisherBadge::Epic => "E",
            PublisherBadge::GooglePlay => "GP",
            _ => "?",
        };
        frame
            .child(
                label()
                    .text(text)
                    .a11y_alt(accessible_name)
                    .font_size(10.)
                    .font_weight(FontWeight::BOLD)
                    .color(SURFACE_DARK),
            )
            .into_element()
    }
}
fn game_rail(
    m: &Model,
    model: State<Model>,
    mut overlay: State<Overlay>,
    visible: &Overlay,
    anchors: State<BTreeMap<PathBuf, f32>>,
) -> impl IntoElement {
    let modal_open = matches!(
        visible,
        Overlay::Library
            | Overlay::Settings(..)
            | Overlay::InstallDetails(_)
            | Overlay::GameActions
            | Overlay::UpdateInfo
    );
    let mut items = rect().width(Size::fill()).spacing(10.).center();
    for install in rail_installs(m) {
        let active = m.selected.as_ref() == Some(&install.path);
        let path = install.path.clone();
        let detail_path = path.clone();
        let title = game_title(&install.game).to_owned();
        let art = game_icon(m, &install.game, 48.);
        let tooltip = format!("{title} · {}", channel_caption(&install));
        let anchor_path = install.path.clone();
        let mut anchors = anchors;
        let slot = rect()
            .width(Size::px(58.))
            .height(Size::px(58.))
            .on_sized(move |e: Event<SizedEventData>| {
                let top = e.area.min_y();
                if anchors.peek().get(&anchor_path).copied() != Some(top) {
                    anchors.write().insert(anchor_path.clone(), top);
                }
            })
            .child(
                TooltipContainer::new(Tooltip::new_text(tooltip.clone()))
                    .position(AttachedPosition::Right)
                    .child(
                        rect()
                            .width(Size::px(58.))
                            .height(Size::px(58.))
                            .corner_radius(12.)
                            .border(
                                Border::new()
                                    .width(2.)
                                    .fill(if active {
                                        (255, 255, 255, 191)
                                    } else {
                                        (255, 255, 255, 0)
                                    })
                                    .alignment(BorderAlignment::Inner),
                            )
                            .center()
                            .child(
                                Button::new()
                                    .flat()
                                    .width(Size::px(54.))
                                    .height(Size::px(54.))
                                    .padding(3.)
                                    .corner_radius(10.)
                                    .background((255, 255, 255, 0))
                                    .hover_background((255, 255, 255, 36))
                                    .enabled(!m.busy && !modal_open && m.confirmation.is_none())
                                    .child(
                                        rect()
                                            .width(Size::px(48.))
                                            .height(Size::px(48.))
                                            .corner_radius(8.)
                                            .border(hairline(0.5))
                                            .shadow((0., 2., 6., 0., (0, 0, 0, 140)))
                                            .background(SURFACE_DARK)
                                            .overflow(Overflow::Clip)
                                            .a11y_role(AccessibilityRole::Image)
                                            .a11y_alt(tooltip)
                                            .center()
                                            .child(art)
                                            .child(channel_badge(&install)),
                                    )
                                    .on_secondary_down(move |_| {
                                        *overlay.write() =
                                            Overlay::InstallDetails(detail_path.clone())
                                    })
                                    .on_press(move |_| {
                                        if model.read().selected.as_ref() == Some(&path) {
                                            *overlay.write() =
                                                Overlay::InstallDetails(path.clone());
                                        } else {
                                            choose_install(overlay, model, path.clone());
                                        }
                                    }),
                            ),
                    ),
            );
        items = items.child(slot);
    }
    rect()
        .width(Size::px(RAIL_WIDTH))
        .height(Size::fill())
        .padding((20., 6.))
        .spacing(12.)
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .corner_radius(STAGE_RADIUS)
        .border(hairline(1.))
        .shadow((0., 2., 8., 0., (0, 0, 0, 115)))
        .background((24, 23, 26, 230))
        .child(
            rect()
                .width(Size::fill())
                .height(Size::px(48.))
                .window_drag()
                .center()
                .child(
                    label()
                        .text("GRIFFR")
                        .font_size(12.)
                        .font_weight(FontWeight::BOLD)
                        .color(WHITE),
                ),
        )
        .child(
            rect()
                .width(Size::fill())
                .height(Size::flex(1.))
                .center()
                .child(ScrollView::new().height(Size::fill()).child(items)),
        )
        .child(
            TooltipContainer::new(Tooltip::new_text("所有遊戲")).child(
                rect()
                    .width(Size::px(52.))
                    .height(Size::px(52.))
                    .corner_radius(8.)
                    .border(
                        Border::new()
                            .width(2.)
                            .fill(if matches!(visible, Overlay::Library) {
                                (255, 255, 255, 191)
                            } else {
                                (255, 255, 255, 0)
                            })
                            .alignment(BorderAlignment::Inner),
                    )
                    .center()
                    .child(
                        Button::new()
                            .flat()
                            .width(Size::fill())
                            .height(Size::fill())
                            .corner_radius(6.)
                            .padding(0.)
                            .enabled(!m.busy && !modal_open && m.confirmation.is_none())
                            .background((255, 255, 255, 0))
                            .hover_background((255, 255, 255, 36))
                            .child(centered_glyph(icon_sized(LIBRARY_ICON, "所有遊戲", 24.)))
                            .on_press(move |_| *overlay.write() = Overlay::Library),
                    ),
            ),
        )
}
fn install_popover(
    m: &Model,
    mut overlay: State<Overlay>,
    install: &RailInstall,
    width: f32,
) -> impl IntoElement {
    let version = m
        .snapshot
        .as_ref()
        .filter(|s| m.snapshot_is_current() && s.local.path == install.path)
        .and_then(|s| s.local.version.as_deref())
        .unwrap_or("—");
    glass()
        .width(Size::px(width))
        .spacing(6.)
        .background((24, 23, 26, 255))
        .backdrop_blur(0.)
        .child(
            rect()
                .horizontal()
                .content(Content::Flex)
                .cross_align(Alignment::Center)
                .child(
                    label()
                        .text(format!("{} · 渠道資訊", game_title(&install.game)))
                        .font_size(16.)
                        .font_weight(FontWeight::BOLD),
                )
                .child(rect().width(Size::flex(1.)))
                .child(
                    Button::new()
                        .flat()
                        .width(Size::px(30.))
                        .height(Size::px(30.))
                        .child(icon(CLOSE_ICON, "關閉渠道資訊"))
                        .on_press(move |_| *overlay.write() = Overlay::None),
                ),
        )
        .child(
            label()
                .text(channel_caption(install))
                .font_size(14.)
                .color(WHITE),
        )
        .child(
            label()
                .text(format!("版本 {version}"))
                .font_size(12.)
                .color(MUTED),
        )
        .child(
            label()
                .text(install.path.to_string_lossy().into_owned())
                .font_size(12.)
                .color(MUTED)
                .max_lines(2),
        )
}

fn modal_backdrop(overlay: State<Overlay>) -> Rect {
    rect()
        .position(Position::new_global().top(0.).left(0.))
        .width(Size::window_percent(100.))
        .height(Size::window_percent(100.))
        .layer(40)
        .backdrop_blur(10.)
        .background((0, 0, 0, 98))
        .on_press(move |_| dismiss_overlay(overlay))
}
fn modal_frame(w: f32, h: f32, width: f32, height: f32) -> Rect {
    rect()
        .position(
            Position::new_global()
                .top((h - height) / 2.)
                .left((w - width) / 2.),
        )
        .layer(41)
        .width(Size::px(width))
        .height(Size::px(height))
        .corner_radius(16.)
        .border(hairline(1.))
        .overflow(Overflow::Clip)
        .background((24, 23, 26, 246))
        .shadow((0., 2., 8., 0., (0, 0, 0, 166)))
        .color(WHITE)
        .a11y_role(AccessibilityRole::Dialog)
        .a11y_alt("啟動器對話框")
}
fn modal_header(title: &str, overlay: State<Overlay>) -> Rect {
    rect()
        .horizontal()
        .width(Size::fill())
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .child(
            label()
                .text(title.to_owned())
                .font_size(22.)
                .font_weight(FontWeight::BOLD),
        )
        .child(rect().width(Size::flex(1.)))
        .child(
            Button::new()
                .flat()
                .width(Size::px(34.))
                .height(Size::px(34.))
                .corner_radius(16.)
                .hover_background((255, 255, 255, 28))
                .child(icon(CLOSE_ICON, "關閉"))
                .on_press(move |_| dismiss_overlay(overlay)),
        )
}
fn library_dialog(m: &Model, model: State<Model>, overlay: State<Overlay>) -> impl IntoElement {
    let groups = grouped_paths(m);
    let mut list = rect().width(Size::fill()).spacing(10.);
    let rows: Vec<_> = groups.into_iter().collect();
    for pair in rows.chunks(2) {
        let mut row = rect()
            .width(Size::fill())
            .horizontal()
            .content(Content::Flex)
            .spacing(12.);
        for (name, paths) in pair {
            let n = name.clone();
            let p = paths.clone();
            let art = game_icon(m, name, 56.);
            let title = game_title(name).to_owned();
            let mut cover = rect()
                .width(Size::fill())
                .height(Size::fill())
                .corner_radius(14.)
                .overflow(Overflow::Clip)
                .background(fallback_fill(name == "Endfield"));
            if let Some(image) = paths.iter().find_map(|path| m.media.get(path)).cloned() {
                cover = cover.child(
                    ImageViewer::new(image)
                        .width(Size::fill())
                        .height(Size::fill())
                        .position(Position::new_absolute().top(0.).left(0.))
                        .aspect_ratio(AspectRatio::Max)
                        .image_cover(ImageCover::Center),
                );
            }
            cover = cover.child(
                rect()
                    .position(Position::new_absolute().top(0.).left(0.))
                    .width(Size::fill())
                    .height(Size::fill())
                    .background(
                        LinearGradient::new()
                            .angle(0.)
                            .stop(((0, 0, 0, 12), 0.))
                            .stop(((0, 0, 0, 160), 100.)),
                    ),
            );
            cover = cover.child(
                rect()
                    .width(Size::fill())
                    .height(Size::fill())
                    .padding(14.)
                    .spacing(7.)
                    .content(Content::Flex)
                    .child(art)
                    .child(rect().height(Size::flex(1.)))
                    .child(
                        label()
                            .text(title)
                            .font_size(17.)
                            .font_weight(FontWeight::BOLD)
                            .color(WHITE),
                    )
                    .child(
                        label()
                            .text(format!(
                                "{} 個已加入的渠道 · {}",
                                p.len(),
                                if group_for(m).as_deref() == Some(n.as_str()) {
                                    "目前選擇"
                                } else {
                                    "選擇遊戲"
                                }
                            ))
                            .font_size(12.)
                            .color(MUTED),
                    ),
            );
            row = row.child(
                Button::new()
                    .flat()
                    .width(Size::flex(1.))
                    .height(Size::px(148.))
                    .padding(0.)
                    .corner_radius(14.)
                    .background((35, 39, 45))
                    .hover_background((255, 255, 255, 30))
                    .enabled(!m.busy)
                    .child(cover)
                    .on_press(move |_| choose_group(overlay, model, n.clone(), p.clone())),
            );
        }
        if pair.len() == 1 {
            row = row.child(rect().width(Size::flex(1.)));
        }
        list = list.child(row);
    }
    if rows.is_empty() {
        list = list.child(
            rect()
                .width(Size::fill())
                .padding(18.)
                .corner_radius(12.)
                .background((41, 44, 49))
                .spacing(8.)
                .child(
                    label()
                        .text("尚未加入遊戲")
                        .font_size(20.)
                        .font_weight(FontWeight::BOLD),
                )
                .child(
                    label()
                        .text("定位現有的遊戲資料夾即可讀取版本與渠道。")
                        .font_size(14.)
                        .color(MUTED),
                ),
        );
    }
    rect()
        .width(Size::fill())
        .height(Size::fill())
        .padding(22.)
        .spacing(12.)
        .content(Content::Flex)
        .child(modal_header("所有遊戲", overlay))
        .child(
            label()
                .text("選擇遊戲，或加入另一個安裝。")
                .font_size(13.)
                .color(MUTED),
        )
        .child(ScrollView::new().height(Size::flex(1.)).child(list))
        .maybe_child((!m.removed_entries.is_empty()).then(|| undo_toast(m, model)))
        .child(
            utility("管理遊戲庫／加入安裝", !m.busy)
                .on_press(move |_| open_settings(overlay, SettingsPage::Library)),
        )
}
fn settings_dialog(
    m: &Model,
    mut model: State<Model>,
    overlay: State<Overlay>,
    draft: State<String>,
    page: SettingsPage,
) -> impl IntoElement {
    let mut nav = rect()
        .width(Size::px(158.))
        .height(Size::fill())
        .padding(14.)
        .spacing(6.)
        .background((23, 25, 28))
        .child(
            label()
                .text("設定")
                .font_size(22.)
                .font_weight(FontWeight::BOLD),
        );
    for (p, name) in [
        (SettingsPage::Launcher, "啟動器"),
        (SettingsPage::Library, "遊戲庫"),
        (SettingsPage::About, "關於"),
    ] {
        nav = nav.child(
            Button::new()
                .flat()
                .width(Size::fill())
                .height(Size::px(40.))
                .corner_radius(8.)
                .padding((0., 10.))
                .background(if page == p {
                    (255, 255, 255, 28)
                } else {
                    (255, 255, 255, 0)
                })
                .hover_background((255, 255, 255, 24))
                .child(
                    rect()
                        .width(Size::fill())
                        .child(label().text(name).font_size(14.).color(WHITE)),
                )
                .on_press(move |_| open_settings(overlay, p)),
        );
    }
    let mut body = rect().width(Size::fill()).spacing(10.);
    match page {
        SettingsPage::Launcher => {
            let resume = m.preferences.resume_last_game;
            let version = m.preferences.show_version;
            body = body
                .child(
                    setting_toggle(
                        "開啟時回到上次遊戲",
                        "啟動器只會讀取安裝狀態，不會自動啟動或更新遊戲。",
                        resume,
                    )
                    .on_press(move |_| {
                        let mut m = model.write();
                        m.preferences.resume_last_game = !resume;
                        m.remember_preferences();
                    }),
                )
                .child(
                    setting_toggle(
                        "顯示遊戲版本",
                        "於左下安裝資訊顯示目前版本；發行渠道始終可見。",
                        version,
                    )
                    .on_press(move |_| {
                        let mut m = model.write();
                        m.preferences.show_version = !version;
                        m.remember_preferences();
                    }),
                )
                .child(
                    rect()
                        .width(Size::fill())
                        .padding(14.)
                        .background((39, 41, 45))
                        .corner_radius(10.)
                        .spacing(8.)
                        .child(
                            label()
                                .text("鍵盤操作")
                                .font_size(16.)
                                .font_weight(FontWeight::BOLD),
                        )
                        .child(
                            label()
                                .text(
                                    "Tab / Enter · 選擇與操作
Esc · 返回
F2 · 啟動器設定
F5 · 重新檢查",
                                )
                                .font_size(13.)
                                .color(MUTED),
                        ),
                );
        }
        SettingsPage::Library => {
            body = body.child(
                rect()
                    .width(Size::fill())
                    .background((39, 41, 45))
                    .corner_radius(10.)
                    .padding(14.)
                    .spacing(10.)
                    .child(
                        label()
                            .text("加入已安裝的遊戲")
                            .font_size(16.)
                            .font_weight(FontWeight::BOLD),
                    )
                    .child(
                        label()
                            .text("輸入安裝資料夾；Griffr 只讀取身份與版本，不搬動檔案。")
                            .font_size(12.)
                            .color(MUTED),
                    )
                    .child(
                        rect()
                            .width(Size::fill())
                            .horizontal()
                            .content(Content::Flex)
                            .spacing(8.)
                            .child(
                                rect().width(Size::flex(1.)).child(
                                    Input::new(draft)
                                        .expanded()
                                        .width(Size::fill())
                                        .placeholder("遊戲安裝資料夾")
                                        .on_submit(move |value: String| {
                                            if !value.trim().is_empty() && !model.read().busy {
                                                inspect(model, PathBuf::from(value.trim()));
                                            }
                                        }),
                                ),
                            )
                            .child(
                                utility("定位", !m.busy && !draft.read().trim().is_empty())
                                    .on_press(move |_| {
                                        inspect(model, PathBuf::from(draft.read().trim()))
                                    }),
                            ),
                    ),
            );
            if m.busy {
                body = body.child(
                    label()
                        .text("正在讀取安裝資料，不會修改遊戲檔案。")
                        .font_size(13.)
                        .color(MUTED),
                );
            } else if let Some(error) = &m.error {
                body = body.child(
                    label()
                        .text(error.clone())
                        .font_size(12.)
                        .color((255, 175, 165)),
                );
            }
            for path in &m.paths {
                let p = path.clone();
                body = body.child(
                    rect()
                        .width(Size::fill())
                        .padding(12.)
                        .corner_radius(10.)
                        .background((39, 41, 45))
                        .spacing(6.)
                        .child(
                            label()
                                .text(m.labels.get(path).cloned().unwrap_or("未辨識的安裝".into()))
                                .font_size(15.)
                                .font_weight(FontWeight::BOLD),
                        )
                        .child(
                            label()
                                .text(path.display().to_string())
                                .font_size(11.)
                                .max_lines(2)
                                .color(MUTED),
                        )
                        .child(
                            utility("從遊戲庫移除", !m.busy)
                                .on_press(move |_| model.write().forget_entry(&p)),
                        ),
                );
            }
        }
        SettingsPage::About => {
            body = body.child(
                rect()
                    .width(Size::fill())
                    .padding(18.)
                    .corner_radius(10.)
                    .background((39, 41, 45))
                    .spacing(8.)
                    .child(
                        label()
                            .text("Griffr")
                            .font_size(24.)
                            .font_weight(FontWeight::BOLD),
                    )
                    .child(
                        label()
                            .text(env!("CARGO_PKG_VERSION"))
                            .font_size(14.)
                            .color(MUTED),
                    )
                    .child(
                        label()
                            .text("獨立遊戲啟動器。資料來自已驗證的發行渠道；不需要登入 Griffr。")
                            .font_size(13.)
                            .color(MUTED),
                    ),
            );
        }
    }
    if let Some(e) = &m.preference_error {
        body = body.child(
            label()
                .text(e.clone())
                .font_size(12.)
                .color((255, 175, 165)),
        );
    }
    rect()
        .width(Size::fill())
        .height(Size::fill())
        .horizontal()
        .content(Content::Flex)
        .child(nav)
        .child(
            rect()
                .width(Size::flex(1.))
                .height(Size::fill())
                .padding(18.)
                .spacing(12.)
                .content(Content::Flex)
                .child(modal_header(
                    match page {
                        SettingsPage::Launcher => "啟動器設定",
                        SettingsPage::Library => "遊戲庫",
                        SettingsPage::About => "關於",
                    },
                    overlay,
                ))
                .child(ScrollView::new().height(Size::flex(1.)).child(body))
                .maybe_child((!m.removed_entries.is_empty()).then(|| undo_toast(m, model))),
        )
}
fn undo_toast(m: &Model, mut model: State<Model>) -> impl IntoElement {
    rect()
        .width(Size::fill())
        .horizontal()
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .padding(10.)
        .corner_radius(10.)
        .spacing(8.)
        .background((34, 74, 65))
        .child(
            rect().width(Size::flex(1.)).child(
                label()
                    .text(format!(
                        "已移出 {} 個安裝，遊戲檔案未刪除。",
                        m.removed_entries.len()
                    ))
                    .font_size(12.)
                    .color(WHITE),
            ),
        )
        .child(utility("撤銷", !m.busy).on_press(move |_| {
            let target = model.write().undo_forget();
            if let Some(path) = target {
                inspect(model, path);
            }
        }))
}
fn setting_toggle(title: &'static str, desc: &'static str, value: bool) -> Button {
    Button::new()
        .flat()
        .width(Size::fill())
        .height(Size::px(88.))
        .padding(14.)
        .corner_radius(10.)
        .background((39, 41, 45))
        .hover_background((48, 50, 54))
        .child(
            rect()
                .width(Size::fill())
                .horizontal()
                .content(Content::Flex)
                .cross_align(Alignment::Center)
                .spacing(12.)
                .child(
                    rect()
                        .width(Size::flex(1.))
                        .spacing(6.)
                        .child(
                            label()
                                .text(title)
                                .font_size(16.)
                                .font_weight(FontWeight::BOLD)
                                .color(WHITE),
                        )
                        .child(label().text(desc).font_size(12.).color(MUTED).max_lines(2)),
                )
                .child(
                    rect()
                        .width(Size::px(53.))
                        .height(Size::px(29.))
                        .corner_radius(15.)
                        .center()
                        .background(if value { (56, 142, 120) } else { (69, 72, 77) })
                        .child(
                            label()
                                .text(if value { "開啟" } else { "關閉" })
                                .font_size(12.)
                                .color(WHITE),
                        ),
                ),
        )
}
fn metric(name: &'static str, value: String) -> impl IntoElement {
    rect()
        .spacing(4.)
        .child(label().text(name).font_size(12.).color(MUTED))
        .child(
            label()
                .text(value)
                .font_size(18.)
                .font_weight(FontWeight::BOLD),
        )
}
fn progress(lane: &LaneView, accent: Rgb) -> impl IntoElement {
    let scope = match lane.lane.scope {
        ProgressScope::Integrity => "完整性",
        ProgressScope::FileEnsure => "遊戲檔案",
        ProgressScope::Vfs => "資源",
        ProgressScope::Archive => "封包",
        ProgressScope::Predownload => "預下載",
    };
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
            .child(label().text(format!("{scope} · {title}")).font_size(12.))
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
    fn rail_preserves_each_install_and_publisher_identity() {
        let a = PathBuf::from("arknights/bili");
        let b = PathBuf::from("arknights/official");
        let y = PathBuf::from("arknights/yostar");
        let e = PathBuf::from("endfield/global");
        let m = Model {
            paths: vec![a.clone(), b.clone(), y.clone(), e.clone()],
            labels: [
                (a.clone(), "Arknights · CN · Bilibili".into()),
                (b.clone(), "Arknights · CN · Official".into()),
                (y.clone(), "Arknights · JP · YoStar".into()),
                (e.clone(), "Endfield · Global · Official".into()),
            ]
            .into_iter()
            .collect(),
            selected: Some(b.clone()),
            ..Model::default()
        };
        let rail = rail_installs(&m);
        assert_eq!(
            rail.iter()
                .map(|item| (&item.path, item.badge))
                .collect::<Vec<_>>(),
            vec![
                (&a, PublisherBadge::Bilibili),
                (&b, PublisherBadge::Hypergryph),
                (&y, PublisherBadge::Yostar),
                (&e, PublisherBadge::Gryphline),
            ]
        );
        assert_eq!(
            rail.iter()
                .filter(|item| Some(&item.path) == m.selected.as_ref())
                .count(),
            1
        );
        assert_eq!(
            PublisherBadge::from_channel("CN · 99/99"),
            PublisherBadge::Unknown
        );
    }
    #[test]
    fn local_status_and_confirmation_do_not_overlap_at_minimum_width() {
        let width = 820.;
        let stage = width - 2. * ROOT_PAD - ROOT_GAP - RAIL_WIDTH;
        assert!(
            FOOTER_LEFT + status_width(width) + 16. <= stage - FOOTER_RIGHT - CONFIRMATION_WIDTH
        );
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
