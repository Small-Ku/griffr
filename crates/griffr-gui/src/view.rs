use super::chrome::{
    CAPTION_GAP, CAPTION_SIZE, INSET, ROOT_GAP, ROOT_PAD, ROOT_RADIUS, SHADOW_BOTTOM, SHADOW_LEFT,
    SHADOW_RIGHT, SHADOW_TOP, STAGE_RADIUS,
};
use super::{
    ask_operation, cancel_inspection, client, fixture, inspect, install_new, perform,
    register_installation, InstallFailure, Model, ACTIVE_JOB,
};
use freya::prelude::*;
use freya::winit::window::ResizeDirection;
use griffr_core::{GameId, GameTarget, ProgressPhase, ProgressScope, GAME_DEFINITIONS};
use griffr_gui::i18n::Text;
use griffr_gui::{
    catalog,
    client::{target_channel_label, Action, LocalDisplay, Primary, Snapshot},
    presentation::{byte_label, LaneStatus, LaneView},
};
use griffr_runtime::MediaLocale;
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
    pill_inner(text, enabled, accent, hover, None, true)
}
fn action_pill(text: impl Into<String>, enabled: bool, accent: Rgb, hover: Rgb) -> Button {
    pill_inner(text, enabled, accent, hover, None, false)
}
fn intent_pill(locale: MediaLocale, intent: Primary, accent: Rgb, hover: Rgb) -> Button {
    let glyph = match intent {
        Primary::Launch => Some(PLAY_ICON),
        Primary::PreviewUpdate | Primary::ResumePatch | Primary::ResumeUpdate => {
            Some(DOWNLOAD_ICON)
        }
        _ => None,
    };
    pill_inner(
        action_text(locale, intent),
        true,
        accent,
        hover,
        glyph,
        false,
    )
}
fn pill_inner(
    text: impl Into<String>,
    enabled: bool,
    accent: Rgb,
    hover: Rgb,
    glyph: Option<&'static [u8]>,
    standalone: bool,
) -> Button {
    let text = text.into();
    let bg = if enabled { accent } else { (160, 160, 160) };
    let hover_bg = if enabled { hover } else { (160, 160, 160) };
    if standalone {
        let mut content = rect()
            .horizontal()
            .width(Size::fill())
            .height(Size::fill())
            .content(Content::Flex)
            .main_align(Alignment::Center)
            .cross_align(Alignment::Center)
            .spacing(8.);
        if let Some(svg) = glyph {
            content = content.child(
                SvgViewer::new(svg)
                    .width(Size::px(CTA_ICON_SIZE))
                    .height(Size::px(CTA_ICON_SIZE))
                    .show_loader(false),
            );
        }
        content = content.child(
            label()
                .text(text)
                .font_size(16.)
                .font_weight(FontWeight::BOLD)
                .max_lines(1),
        );
        return Button::new()
            .filled()
            .width(Size::px(CTA_WIDTH))
            .height(Size::px(CTA_HEIGHT))
            .corner_radius(CTA_HEIGHT / 2.)
            .enabled(enabled)
            .background(bg)
            .hover_background(hover_bg)
            .color(SURFACE_DARK)
            .child(content);
    }

    // The cap, label slot and menu are separate layout roles. The reference
    // reserves the leading icon's cap, then centers the label in its own
    // remaining region; the overall pill grows only with the real label.
    let leading_width = if glyph.is_some() {
        CTA_ICON_LEFT + CTA_ICON_SIZE + CTA_TEXT_GAP
    } else {
        0.
    };
    let label_min = ACTION_ROW_WIDTH - CTA_HEIGHT - leading_width;
    let mut content = rect()
        .horizontal()
        .width(Size::Inner)
        .height(Size::px(CTA_HEIGHT))
        .cross_align(Alignment::Center);
    if let Some(svg) = glyph {
        content = content.child(
            rect()
                .width(Size::px(leading_width))
                .height(Size::px(CTA_HEIGHT))
                .padding((0., CTA_TEXT_GAP, 0., CTA_ICON_LEFT))
                .center()
                .child(
                    SvgViewer::new(svg)
                        .width(Size::px(CTA_ICON_SIZE))
                        .height(Size::px(CTA_ICON_SIZE))
                        .show_loader(false),
                ),
        );
    }
    content = content.child(
        rect()
            .width(Size::Inner)
            .min_width(Size::px(label_min))
            .height(Size::px(CTA_HEIGHT))
            .padding((
                0.,
                CTA_TEXT_PAD_RIGHT,
                0.,
                if glyph.is_some() {
                    0.
                } else {
                    CTA_TEXT_PAD_RIGHT
                },
            ))
            .center()
            .child(
                label()
                    .width(Size::Inner)
                    .text(text)
                    .font_size(16.)
                    .font_weight(FontWeight::BOLD)
                    .max_lines(1),
            ),
    );
    Button::new()
        .flat()
        .width(Size::Inner)
        .height(Size::px(CTA_HEIGHT))
        .padding(0.)
        .corner_radius(0.)
        .enabled(enabled)
        .background(bg)
        .hover_background(hover_bg)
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
fn menu_item(text: impl Into<String>, enabled: bool) -> Button {
    Button::new()
        .flat()
        .width(Size::fill())
        .height(Size::px(38.))
        .padding((0., 10.))
        .corner_radius(6.)
        .enabled(enabled)
        .background((20, 22, 25, 0))
        .hover_background((255, 255, 255, 28))
        .color(WHITE)
        .child(
            rect()
                .width(Size::fill())
                .child(label().text(text.into()).font_size(13.5).max_lines(1)),
        )
}
fn action_status(locale: MediaLocale, a: Action) -> &'static str {
    match a {
        Action::Launch => Text::LaunchRunning.get(locale),
        Action::LaunchPreflight => Text::PreflightRunning.get(locale),
        Action::UpdatePreview => Text::UpdatePlanRunning.get(locale),
        Action::VerifyPreview => Text::VerifyPlanRunning.get(locale),
        Action::Update => Text::UpdateRunning.get(locale),
        Action::Recover => Text::ResumeUpdateRunning.get(locale),
        Action::Verify => Text::VerifyRunning.get(locale),
        Action::Repair => Text::RepairRunning.get(locale),
    }
}
fn action_text(locale: MediaLocale, p: Primary) -> &'static str {
    match p {
        Primary::Launch => Text::Launch.get(locale),
        Primary::PreviewUpdate => Text::Update.get(locale),
        Primary::ResumePatch => Text::ResumeUpdate.get(locale),
        Primary::ResumeUpdate => Text::ResumeUpdate.get(locale),
        Primary::ResumeRepair => Text::ResumeRepair.get(locale),
        Primary::Blocked => Text::LaunchBlocked.get(locale),
        Primary::Retry => Text::Refresh.get(locale),
    }
}
#[derive(Clone, Copy)]
struct CatalogView {
    model: State<Model>,
    overlay: State<Overlay>,
    selection: State<GameId>,
    expanded: State<bool>,
    install_draft: State<String>,
    library_draft: State<String>,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum Overlay {
    None,
    Catalog,
    NewInstall(GameTarget),
    AddExisting,
    GameActions,
    Confirmation,
    Settings(SettingsPage, SettingsBack),
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum SettingsPage {
    Launcher,
    About,
}
#[derive(Clone, Debug, PartialEq, Eq)]
enum SettingsBack {
    Home,
    Catalog,
    Install(GameTarget),
}
fn open_settings(mut overlay: State<Overlay>, page: SettingsPage) {
    let back = match &*overlay.read() {
        Overlay::Catalog | Overlay::AddExisting => SettingsBack::Catalog,
        Overlay::NewInstall(target) => SettingsBack::Install(target.clone()),
        Overlay::Settings(_, back) => back.clone(),
        _ => SettingsBack::Home,
    };
    *overlay.write() = Overlay::Settings(page, back);
}

fn dismiss_overlay(mut overlay: State<Overlay>) {
    let next = match &*overlay.read() {
        Overlay::Settings(_, SettingsBack::Install(target)) => Overlay::NewInstall(target.clone()),
        Overlay::Settings(_, SettingsBack::Catalog)
        | Overlay::NewInstall(_)
        | Overlay::AddExisting => Overlay::Catalog,
        _ => Overlay::None,
    };
    *overlay.write() = next;
}

fn game_title(locale: MediaLocale, group: &str) -> &str {
    match group {
        "Arknights" => Text::Arknights.get(locale),
        "Endfield" => Text::Endfield.get(locale),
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
pub(super) fn app() -> impl IntoElement {
    use_init_theme(dark_theme);
    let mut model = use_state(Model::initial);
    let banner_ids = use_hook(BannerCarouselIds::new);
    let banner_hover = use_state(BannerHover::default);
    let banner_area = use_state(Area::zero);
    let banner_timer_cancel: std::rc::Rc<std::cell::RefCell<Option<std::sync::mpsc::Sender<()>>>> =
        use_hook(Default::default);
    let banner_timer_drop = banner_timer_cancel.clone();
    use_drop(move || {
        if let Some(prev) = banner_timer_drop.borrow_mut().take() {
            let _ = prev.send(());
        }
    });
    let draft = use_state(String::new);
    let install_draft = use_state(String::new);
    let catalog_game = use_state(|| GameId::ENDFIELD);
    let mut catalog_expanded = use_state(|| false);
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
            Overlay::Catalog
        }
    });
    let catalog_view = CatalogView {
        model,
        overlay,
        selection: catalog_game,
        expanded: catalog_expanded,
        install_draft,
        library_draft: draft,
    };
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
    let modal_open = matches!(
        visible_overlay,
        Overlay::Settings(..) | Overlay::AddExisting
    );
    let popover_open = matches!(visible_overlay, Overlay::GameActions);
    #[cfg(target_os = "windows")]
    super::MODAL_OPEN.store(modal_open || popover_open, Ordering::Release);
    let locale = m.preferences.locale;
    let registered = m.paths.clone();
    use_side_effect_with_deps(&registered, move |paths| {
        let paths: Vec<_> = {
            let current = model.peek();
            paths
                .iter()
                .filter(|path| !current.locals.contains_key(*path))
                .cloned()
                .collect()
        };
        if paths.is_empty() {
            return;
        }
        let (sender, receiver) = async_channel::unbounded();
        std::thread::spawn(move || {
            for path in paths {
                let local = client().local(&path).ok();
                if sender.send_blocking((path, local)).is_err() {
                    break;
                }
            }
        });
        spawn_in_window(async move {
            while let Ok((path, local)) = receiver.recv().await {
                let mut m = model.write();
                if m.paths.contains(&path) {
                    m.locals.entry(path).or_insert(local);
                }
            }
        });
    });
    use_side_effect_with_deps(&locale, move |locale| {
        let locale = *locale;
        let (sender, receiver) = async_channel::unbounded();
        for game in GAME_DEFINITIONS {
            let sender = sender.clone();
            let id = game.game_id();
            std::thread::spawn(move || {
                let icon = client().game_icon(id.as_str());
                // Strictly query `get_game_image` catalog artwork (never home `get_main_bg_image`).
                let artwork = catalog::targets(&id)
                    .into_iter()
                    .find_map(|target| {
                        let art = client().catalog_artwork(&target, locale);
                        (art.background.is_some() || art.cover.is_some()).then_some(art)
                    })
                    .unwrap_or_default();
                let _ = sender.send_blocking((id, icon, artwork));
            });
        }
        drop(sender);
        spawn_in_window(async move {
            while let Ok((game, icon, artwork)) = receiver.recv().await {
                let mut m = model.write();
                if m.preferences.locale != locale {
                    return;
                }
                if let Some(icon) = icon {
                    m.icons.insert(game.as_str().into(), icon);
                }
                m.catalog_artwork.insert(game.as_str().into(), artwork);
            }
        });
    });
    let feed_key = m
        .snapshot
        .as_ref()
        .filter(|_| m.snapshot_is_current())
        .and_then(|snapshot| {
            Some((
                snapshot.local.path.clone(),
                snapshot.local.target().ok()?,
                locale,
            ))
        });
    use_side_effect_with_deps(&feed_key, move |key| {
        let Some((path, target, locale)) = key.clone() else {
            return;
        };
        let (sender, receiver) = async_channel::bounded(1);
        let generation = model.peek().inspection_generation;
        let request_target = target.clone();
        std::thread::spawn(move || {
            let _ = sender.send_blocking(client().media(&request_target, locale));
        });
        spawn_in_window(async move {
            if let Ok(media) = receiver.recv().await {
                let mut m = model.write();
                if m.accepts_inspection(generation)
                    && m.selected.as_ref() == Some(&path)
                    && m.preferences.locale == locale
                {
                    if let Some(bg) = &media.background {
                        m.home_media.insert(path.clone(), bg.clone());
                    }
                    m.feed_key = Some((path, target, locale));
                    m.feed = media;
                    m.news_tab = 0;
                    m.banner_index = 0;
                    m.banner_revision = m.banner_revision.wrapping_add(1);
                }
            }
        });
    });
    let window = Platform::get().current_window();
    let size = *window.root_size.read();
    let banner_count = selected_media(&m)
        .filter(|media| !media.news.is_empty())
        .map_or(0, |media| media.banners.len());
    let banner_interactive = matches!(visible_overlay, Overlay::None)
        && banner_count > 1
        && news_width(size.width) >= NEWS_BANNER_MIN_PANEL_WIDTH;
    let focused_a11y_id = *window.focused_accessibility_id.read();
    let keyboard_nav = *window.navigation_mode.read() == NavigationMode::Keyboard;
    let banner_focused =
        banner_interactive && keyboard_nav && banner_ids.contains(focused_a11y_id, banner_count);
    let banner_hovered = *banner_hover.read() != BannerHover::Outside;
    let banner_ui = BannerUi {
        ids: banner_ids,
        area: banner_area,
        hover: banner_hover,
        focused_a11y_id,
        keyboard_nav,
    };
    let mut reset_banner_hover = banner_hover;
    use_side_effect_with_deps(&banner_interactive, move |active| {
        if !*active {
            reset_banner_hover.set_if_modified(BannerHover::Outside);
        }
    });
    let banner_timer_key = (
        banner_interactive && !banner_hovered && !banner_focused,
        m.feed_key.clone(),
        banner_count,
        m.banner_revision,
    );
    use_side_effect_with_deps(&banner_timer_key, move |(enabled, key, count, rev)| {
        if let Some(prev) = banner_timer_cancel.borrow_mut().take() {
            let _ = prev.send(());
        }
        if !*enabled || *count <= 1 || key.is_none() {
            return;
        }
        let (cancel_tx, cancel_rx) = std::sync::mpsc::channel::<()>();
        let (tick_tx, tick_rx) = async_channel::bounded::<()>(1);
        *banner_timer_cancel.borrow_mut() = Some(cancel_tx);
        std::thread::spawn(move || loop {
            match cancel_rx.recv_timeout(BANNER_AUTOPLAY_INTERVAL) {
                Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => match tick_tx.try_send(()) {
                    Ok(()) | Err(async_channel::TrySendError::Full(())) => {}
                    Err(async_channel::TrySendError::Closed(_)) => break,
                },
            }
        });
        let expected_key = key.clone();
        let expected_rev = *rev;
        let expected_count = *count;
        spawn_in_window(async move {
            while tick_rx.recv().await.is_ok() {
                let (vis_tx, vis_rx) = async_channel::bounded::<bool>(1);
                Platform::get().with_window(Platform::window_id(), move |w| {
                    let visible =
                        !w.is_minimized().unwrap_or(false) && w.is_visible() != Some(false);
                    let _ = vis_tx.try_send(visible);
                });
                let Ok(visible) = vis_rx.recv().await else {
                    break;
                };
                if !visible {
                    continue;
                }
                let mut m = model.write();
                if m.feed_key != expected_key
                    || m.banner_revision != expected_rev
                    || m.feed.banners.len() != expected_count
                {
                    break;
                }
                m.banner_index = (m.banner_index + 1) % expected_count;
            }
        });
    });
    let mut maximized = use_state(|| false);
    let square = *maximized.read();
    use_side_effect_with_deps(&size, move |_| {
        Platform::get().with_window(Platform::window_id(), move |w| {
            maximized.set(w.is_maximized())
        })
    });

    let (shadow_top, shadow_right, shadow_bottom, shadow_left) = if square {
        (0., 0., 0., 0.)
    } else {
        (SHADOW_TOP, SHADOW_RIGHT, SHADOW_BOTTOM, SHADOW_LEFT)
    };
    let shell_width = (size.width - shadow_left - shadow_right).max(0.);
    let shell_height = (size.height - shadow_top - shadow_bottom).max(0.);

    // Native #bgWidget shell with outer drop shadow distinct from the inner
    // rail/stage web shadow. Avoid Overflow::Clip on the shell so child
    // shadows are never clipped at the shell corners; the stage clips content.
    let shell = rect()
        .width(Size::fill())
        .height(Size::fill())
        .horizontal()
        .content(Content::Flex)
        .padding(if square { 0. } else { ROOT_PAD })
        .spacing(if square { 0. } else { ROOT_GAP })
        .corner_radius(if square { 0. } else { ROOT_RADIUS })
        .background(if square {
            (24, 23, 26, 255)
        } else {
            // Native QSS #bgWidget: rgba(189, 189, 189, 88)
            (189, 189, 189, 88)
        });
    let shell = if square {
        shell
    } else {
        // Matches native 16/16/16/18 near-black outer drop shadow profile
        // (max alpha ~82 bottom, ~66 sides, ~50 top; bottom-weighted).
        shell.shadow((0., 2., 13., 1., (0, 0, 0, 124)))
    };
    let stage = rect()
        .width(Size::flex(1.))
        .height(Size::fill())
        .corner_radius(if square { 0. } else { STAGE_RADIUS })
        .overflow(Overflow::Clip);
    let stage = if square {
        stage
    } else {
        // Match rail's web shadow: 0 2px 8px 0 rgba(0, 0, 0, 0.45).
        stage.shadow((0., 2., 8., 0., (0, 0, 0, 115)))
    };
    let shell = shell
        .child(game_rail(
            &m,
            model,
            overlay,
            &visible_overlay,
            catalog_game,
            shell_height - if square { 0. } else { 2. * ROOT_PAD },
            square,
        ))
        .child(
            stage.child(match &visible_overlay {
                Overlay::Catalog
                | Overlay::AddExisting
                | Overlay::Settings(_, SettingsBack::Catalog) => catalog_page(
                    &m,
                    catalog_view,
                    shell_height - if square { 0. } else { 2. * ROOT_PAD },
                    !modal_open,
                )
                .into_element(),
                Overlay::NewInstall(target)
                | Overlay::Settings(_, SettingsBack::Install(target)) => new_install_page(
                    &m,
                    model,
                    overlay,
                    target,
                    install_draft,
                    draft,
                    !modal_open,
                )
                .into_element(),
                _ => {
                    home(&m, catalog_view, &visible_overlay, shell_width, &banner_ui).into_element()
                }
            }),
        );

    let mut root = rect()
        .width(Size::fill())
        .height(Size::fill())
        .padding((shadow_top, shadow_right, shadow_bottom, shadow_left))
        .on_global_key_down(move |e: Event<KeyboardEventData>| {
            if e.key == Key::Named(NamedKey::Escape) && !model.peek().busy {
                if model.read().confirmation.is_some() && !model.read().busy {
                    model.write().confirmation = None;
                } else if matches!(*overlay.peek(), Overlay::Catalog) && *catalog_expanded.peek() {
                    catalog_expanded.set(false);
                } else if !matches!(*overlay.peek(), Overlay::Catalog)
                    || model.peek().selected.is_some()
                {
                    dismiss_overlay(overlay);
                }
            } else if e.key == Key::Named(NamedKey::F2)
                && !model.peek().busy
                && !matches!(*overlay.peek(), Overlay::AddExisting)
            {
                model.write().confirmation = None;
                open_settings(overlay, SettingsPage::Launcher);
            } else if e.key == Key::Named(NamedKey::F5)
                && !model.read().busy
                && matches!(*overlay.read(), Overlay::None | Overlay::GameActions)
                && model.read().confirmation.is_none()
            {
                let path = model.read().selected.clone();
                if let Some(path) = path {
                    choose_install(overlay, model, path);
                }
            }
        })
        .child(shell)
        .child(
            rect()
                .position(
                    Position::new_global()
                        .top(shadow_top + if square { 0. } else { ROOT_PAD })
                        .left(
                            shadow_left
                                + if square {
                                    RAIL_WIDTH
                                } else {
                                    ROOT_PAD + RAIL_WIDTH + ROOT_GAP
                                },
                        ),
                )
                .width(Size::px(
                    (shell_width
                        - if square {
                            RAIL_WIDTH
                        } else {
                            ROOT_PAD + RAIL_WIDTH + ROOT_GAP
                        }
                        - (INSET + 4. * CAPTION_SIZE + 3. * CAPTION_GAP + 8.))
                        .max(0.),
                ))
                .height(Size::px(
                    if square { 0. } else { INSET - ROOT_PAD } + CAPTION_SIZE,
                ))
                .layer(10)
                .window_drag(),
        )
        .child(window_controls(
            locale,
            size.width,
            square,
            !m.busy,
            !modal_open && !popover_open,
            m.confirmation.is_none(),
            overlay,
        ));
    if !square {
        for (direction, pos, w, h) in resize_regions_with_margins(
            shell_width,
            shell_height,
            shadow_top,
            shadow_right,
            shadow_bottom,
            shadow_left,
        ) {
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
                .position(
                    Position::new_global()
                        .top(shadow_top + 70.)
                        .right(shadow_right + 30.),
                )
                .width(Size::px(340.))
                .layer(43)
                .child(undo_toast(&m, model, overlay)),
        );
    }
    match visible_overlay {
        Overlay::AddExisting => {
            root = root
                .child(modal_backdrop(
                    overlay,
                    shadow_top,
                    shadow_left,
                    shell_width,
                    shell_height,
                    square,
                ))
                .child(
                    modal_frame(
                        locale,
                        shadow_left,
                        shadow_top,
                        shell_width,
                        shell_height,
                        580.,
                        310.,
                    )
                    .child(add_existing(&m, model, overlay, draft)),
                );
        }
        Overlay::Settings(page, _) => {
            root = root
                .child(modal_backdrop(
                    overlay,
                    shadow_top,
                    shadow_left,
                    shell_width,
                    shell_height,
                    square,
                ))
                .child(SettingsDialog {
                    model,
                    overlay,
                    page,
                    window_size: Size2D::new(shell_width, shell_height),
                    shell_origin: (shadow_left, shadow_top),
                });
        }
        _ => {}
    }
    root
}

fn selected_media(m: &Model) -> Option<&griffr_runtime::LauncherMedia> {
    let (path, target, locale) = m.feed_key.as_ref()?;
    let local = m
        .checking_local
        .as_ref()
        .or_else(|| m.snapshot.as_ref().map(|snapshot| &snapshot.local))?;
    (m.selected.as_ref() == Some(path)
        && *locale == m.preferences.locale
        && &local.path == path
        && local.target().ok().as_ref() == Some(target))
    .then_some(&m.feed)
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BannerHover {
    #[default]
    Outside,
    Artwork,
    Previous,
    Next,
    Pagination(Option<usize>),
}

#[derive(Clone)]
struct BannerCarouselIds {
    slide: AccessibilityId,
    prev: AccessibilityId,
    next: AccessibilityId,
    dots: std::rc::Rc<std::cell::RefCell<Vec<AccessibilityId>>>,
}

impl BannerCarouselIds {
    fn new() -> Self {
        Self {
            slide: AccessibilityId::new_unique(),
            prev: AccessibilityId::new_unique(),
            next: AccessibilityId::new_unique(),
            dots: std::rc::Rc::new(std::cell::RefCell::new(Vec::new())),
        }
    }

    fn dot(&self, index: usize) -> AccessibilityId {
        let mut dots = self.dots.borrow_mut();
        while dots.len() <= index {
            dots.push(AccessibilityId::new_unique());
        }
        dots[index]
    }

    fn contains(&self, id: AccessibilityId, count: usize) -> bool {
        if id == self.slide || id == self.prev || id == self.next {
            return true;
        }
        self.dots.borrow().iter().take(count).any(|dot| *dot == id)
    }
}

fn step_banner(mut model: State<Model>, count: usize, forward: bool) {
    if count <= 1 {
        return;
    }
    let mut m = model.write();
    if m.feed.banners.len() != count {
        return;
    }
    let current = m.banner_index % count;
    m.banner_index = if forward {
        (current + 1) % count
    } else {
        (current + count - 1) % count
    };
    m.banner_revision = m.banner_revision.wrapping_add(1);
}

fn select_banner(mut model: State<Model>, count: usize, target: usize) {
    if count <= 1 || target >= count {
        return;
    }
    let mut m = model.write();
    if m.feed.banners.len() != count {
        return;
    }
    if m.banner_index % count == target {
        return;
    }
    m.banner_index = target;
    m.banner_revision = m.banner_revision.wrapping_add(1);
}

struct BannerUi {
    ids: BannerCarouselIds,
    area: State<Area>,
    hover: State<BannerHover>,
    focused_a11y_id: AccessibilityId,
    keyboard_nav: bool,
}

impl BannerUi {
    fn keyboard_focus_within(&self, count: usize) -> bool {
        self.keyboard_nav && self.ids.contains(self.focused_a11y_id, count)
    }
}

struct BannerArrowSpec {
    id: AccessibilityId,
    label: &'static str,
    left_side: bool,
    focused: bool,
}

fn banner_arrow(spec: BannerArrowSpec, model: State<Model>, banner_count: usize) -> Element {
    let BannerArrowSpec {
        id,
        label: label_text,
        left_side,
        focused,
    } = spec;
    let pos = Position::new_absolute().top((NEWS_HEIGHT - BANNER_ARROW_HEIGHT) * 0.5);
    let pos = if left_side {
        pos.left(8.)
    } else {
        pos.right(8.)
    };
    let border = if focused {
        Border::new()
            .width(1.5)
            .fill((255, 255, 255, 230))
            .alignment(BorderAlignment::Inner)
    } else {
        hairline(1.)
    };
    rect()
        .key(if left_side {
            "banner-prev"
        } else {
            "banner-next"
        })
        .a11y_id(id)
        .a11y_role(AccessibilityRole::Button)
        .a11y_focusable(Focusable::Enabled)
        .a11y_alt(label_text)
        .layer(6)
        .position(pos)
        .width(Size::px(BANNER_ARROW_WIDTH))
        .height(Size::px(BANNER_ARROW_HEIGHT))
        .corner_radius(BANNER_ARROW_WIDTH * 0.5)
        .border(border)
        .background((24, 23, 26, 180))
        .center()
        .cursor(CursorIcon::Pointer)
        .on_press(move |_| step_banner(model, banner_count, !left_side))
        .child(
            rect()
                .width(Size::px(16.))
                .height(Size::px(16.))
                .center()
                .rotate(if left_side { 90. } else { -90. })
                .child(
                    SvgViewer::new(CHEVRON_ICON)
                        .width(Size::px(16.))
                        .height(Size::px(16.))
                        .show_loader(false),
                ),
        )
        .into_element()
}

fn banner_carousel(
    banners: &[griffr_runtime::NewsBanner],
    active_index: usize,
    banner_width: f32,
    locale: MediaLocale,
    interactive: bool,
    model: State<Model>,
    banner_ui: &BannerUi,
) -> Element {
    let count = banners.len();
    let active = active_index % count;
    let banner = &banners[active];
    let slide_url = banner.url.as_deref().filter(|_| interactive);
    let art = rect()
        .key(("banner-slide", active))
        .width(Size::fill())
        .height(Size::fill())
        .overflow(Overflow::Clip)
        .background((24, 23, 26, 200))
        .child(
            ImageViewer::new(banner.image.clone())
                .width(Size::fill())
                .height(Size::fill())
                .aspect_ratio(AspectRatio::Max)
                .image_cover(ImageCover::Center),
        );
    if count == 1 {
        return rect()
            .width(Size::px(banner_width))
            .height(Size::fill())
            .overflow(Overflow::Clip)
            .child(news_link(art, slide_url))
            .into_element();
    }

    let ids = &banner_ui.ids;
    let mut area = banner_ui.area;
    let mut banner_hover = banner_ui.hover;
    let focused_a11y_id = banner_ui.focused_a11y_id;
    let hover = *banner_hover.read();
    let focus_within = interactive && banner_ui.keyboard_focus_within(count);
    let dot_hit =
        ((banner_width - 2. * BANNER_INDICATOR_RIGHT) / count as f32).min(BANNER_INDICATOR_HIT);
    let dot_pad_x = (dot_hit * 0.15).min(BANNER_INDICATOR_PAD_X);
    let slide_label = format!(
        "{} ({}/{})",
        Text::BannerCarousel.get(locale),
        active + 1,
        count
    );
    let slide_rect = art
        .a11y_id(ids.slide)
        .a11y_alt(slide_label)
        .a11y_focusable(if interactive {
            Focusable::Enabled
        } else {
            Focusable::Disabled
        });
    let slide_rect = if slide_url.is_none() {
        slide_rect.a11y_role(AccessibilityRole::Group)
    } else {
        slide_rect
    };

    let mut container = rect()
        .width(Size::px(banner_width))
        .height(Size::fill())
        .overflow(Overflow::Clip)
        .a11y_role(AccessibilityRole::Region)
        .a11y_alt(Text::BannerCarousel.get(locale))
        .on_sized(move |e: Event<SizedEventData>| {
            area.set_if_modified(e.area);
        })
        .on_global_pointer_move(move |e: Event<PointerEventData>| {
            if !interactive || !matches!(e.data(), PointerEventData::Mouse(_)) {
                return;
            }
            let area = *area.peek();
            let cursor = e.global_location().cast::<f32>();
            let next = if !area.contains(cursor) {
                BannerHover::Outside
            } else {
                let x = cursor.x - area.min_x();
                let y = cursor.y - area.min_y();
                if y >= area.height() - BANNER_PAGINATION_ZONE_HEIGHT {
                    let dot_x =
                        x - (area.width() - BANNER_INDICATOR_RIGHT - count as f32 * dot_hit);
                    let dot_y = area.height() - BANNER_INDICATOR_BOTTOM - y;
                    let dot = if dot_x >= 0. && (0. ..=BANNER_INDICATOR_HIT).contains(&dot_y) {
                        let index = (dot_x / dot_hit) as usize;
                        (index < count).then_some(index)
                    } else {
                        None
                    };
                    BannerHover::Pagination(dot)
                } else if x < BANNER_ARROW_ZONE_WIDTH {
                    BannerHover::Previous
                } else if x >= area.width() - BANNER_ARROW_ZONE_WIDTH {
                    BannerHover::Next
                } else {
                    BannerHover::Artwork
                }
            };
            banner_hover.set_if_modified(next);
        })
        .on_pointer_leave(move |_| {
            banner_hover.set_if_modified(BannerHover::Outside);
        })
        .on_key_down(move |e: Event<KeyboardEventData>| {
            if !interactive {
                return;
            }
            match e.key {
                Key::Named(NamedKey::ArrowLeft) => {
                    e.stop_propagation();
                    step_banner(model, count, false);
                }
                Key::Named(NamedKey::ArrowRight) => {
                    e.stop_propagation();
                    step_banner(model, count, true);
                }
                Key::Named(NamedKey::Home) => {
                    e.stop_propagation();
                    select_banner(model, count, 0);
                }
                Key::Named(NamedKey::End) => {
                    e.stop_propagation();
                    select_banner(model, count, count.saturating_sub(1));
                }
                _ => {}
            }
        })
        .child(news_link(slide_rect, slide_url));

    for (left_side, id, name, zone) in [
        (true, ids.prev, Text::PreviousBanner, BannerHover::Previous),
        (false, ids.next, Text::NextBanner, BannerHover::Next),
    ] {
        if interactive && (focus_within || hover == zone) {
            container = container.child(banner_arrow(
                BannerArrowSpec {
                    id,
                    label: name.get(locale),
                    left_side,
                    focused: banner_ui.keyboard_nav && focused_a11y_id == id,
                },
                model,
                count,
            ));
        }
    }
    if interactive && (focus_within || matches!(hover, BannerHover::Pagination(_))) {
        let mut indicators = rect()
            .key("banner-indicators")
            .layer(6)
            .position(
                Position::new_absolute()
                    .right(BANNER_INDICATOR_RIGHT)
                    .bottom(BANNER_INDICATOR_BOTTOM),
            )
            .height(Size::px(BANNER_INDICATOR_HIT))
            .horizontal()
            .cross_align(Alignment::Center);
        for i in 0..count {
            let dot_id = ids.dot(i);
            let selected = i == active;
            let dot_focused = banner_ui.keyboard_nav && focused_a11y_id == dot_id;
            let dot_hovered = hover == BannerHover::Pagination(Some(i));
            let dot_label = format!("{} ({}/{})", Text::BannerCarousel.get(locale), i + 1, count);
            let mut dot = rect()
                .key(("banner-dot", i))
                .a11y_id(dot_id)
                .a11y_role(AccessibilityRole::Button)
                .a11y_focusable(Focusable::Enabled)
                .a11y_alt(dot_label)
                .a11y_builder(move |node| node.set_selected(selected))
                .width(Size::px(dot_hit))
                .height(Size::px(BANNER_INDICATOR_HIT))
                .padding((BANNER_INDICATOR_PAD_Y, dot_pad_x))
                .corner_radius(2.)
                .cursor(CursorIcon::Pointer)
                .on_press(move |_| select_banner(model, count, i));
            if dot_focused {
                dot = dot.border(
                    Border::new()
                        .width(1.)
                        .fill((255, 255, 255, 230))
                        .alignment(BorderAlignment::Inner),
                );
            }
            dot = dot.child(rect().width(Size::fill()).height(Size::fill()).background(
                if selected || dot_hovered {
                    (255, 255, 255, 255)
                } else {
                    (255, 255, 255, 140)
                },
            ));
            indicators = indicators.child(dot);
        }

        container = container.child(indicators);
    }

    container.into_element()
}

fn news_card(
    m: &Model,
    model: State<Model>,
    width: f32,
    accent: Rgb,
    interactive: bool,
    banner_ui: &BannerUi,
) -> Option<Element> {
    let media = selected_media(m)?;
    let sections = &media.news;
    let active_tab = m.news_tab.min(sections.len().saturating_sub(1));
    let section = sections.get(active_tab)?;
    // Reference Gryphline proportions: 600x146 logical (260px 16:9 banner + 340px news panel)
    // = 900x219 physical at 150% DPI. Hide the banner below 440px so titles remain readable.
    let show_banner = !media.banners.is_empty() && width >= NEWS_BANNER_MIN_PANEL_WIDTH;
    let banner_width = if width >= 560. {
        NEWS_BANNER_WIDTH
    } else {
        (width * 0.43).clamp(168., NEWS_BANNER_WIDTH)
    };
    let mut tabs = rect()
        .horizontal()
        .width(Size::fill())
        .height(Size::px(NEWS_TABS_HEIGHT))
        .padding((0., 10.))
        .spacing(4.)
        .background((24, 23, 26, 184))
        .backdrop_blur(6.)
        .cross_align(Alignment::Center);
    for (i, section) in sections.iter().enumerate() {
        tabs = tabs.child(NewsTab {
            model,
            index: i,
            name: section.tab_name.to_ascii_uppercase(),
            enabled: interactive,
            selected: i == active_tab,
            accent,
        });
    }
    let mut list = rect().width(Size::fill()).padding((0., 8.)).spacing(0.);
    for item in &section.items {
        let mut row = rect()
            .width(Size::fill())
            .height(Size::px(NEWS_ROW_HEIGHT))
            .horizontal()
            .content(Content::Flex)
            .cross_align(Alignment::Center)
            .spacing(8.)
            .padding((0., 8.))
            .corner_radius(4.)
            .child(
                label()
                    .width(Size::flex(1.))
                    .text(item.text.clone())
                    .text_overflow(TextOverflow::Ellipsis)
                    .font_size(12.5)
                    .color(WHITE)
                    .max_lines(1),
            );
        if let Some(date) = &item.date_label {
            row = row.child(
                label()
                    .text(date.clone())
                    .font_size(11.5)
                    .color(MUTED)
                    .max_lines(1),
            );
        }
        list = list.child(news_link(row, item.url.as_deref().filter(|_| interactive)));
    }
    let mut panel = rect()
        .width(Size::px(width))
        .height(Size::px(NEWS_HEIGHT))
        .padding(0.)
        .spacing(0.)
        .corner_radius(16.)
        .border(hairline(0.5))
        .color(WHITE)
        .horizontal()
        .content(Content::Flex)
        .overflow(Overflow::Clip);
    if show_banner {
        panel = panel.child(banner_carousel(
            &media.banners,
            m.banner_index,
            banner_width,
            m.preferences.locale,
            interactive,
            model,
            banner_ui,
        ));
    }
    Some(
        panel
            .child(
                rect()
                    .width(Size::flex(1.))
                    .height(Size::fill())
                    .content(Content::Flex)
                    .child(tabs)
                    .child(
                        rect()
                            .width(Size::fill())
                            .height(Size::flex(1.))
                            .padding((8., 0.))
                            .background((24, 23, 26, 148))
                            .backdrop_blur(6.)
                            .child(
                                ScrollView::new()
                                    .key(("news", active_tab))
                                    .height(Size::fill())
                                    .child(list),
                            ),
                    ),
            )
            .into_element(),
    )
}

#[derive(Clone, PartialEq)]
struct NewsTab {
    model: State<Model>,
    index: usize,
    name: String,
    enabled: bool,
    selected: bool,
    accent: Rgb,
}

impl Component for NewsTab {
    fn render(&self) -> impl IntoElement {
        const UNDERLINE_INSET: f32 = 3.;
        let mut label_width = use_state(|| 0_f32);
        let mut model = self.model;
        let index = self.index;
        Button::new()
            .flat()
            .padding((0., 8.))
            .height(Size::fill())
            .enabled(self.enabled)
            .background((255, 255, 255, 0))
            .hover_background((255, 255, 255, 18))
            .child(
                rect()
                    .height(Size::fill())
                    .main_align(Alignment::End)
                    .cross_align(Alignment::Center)
                    .child(
                        label()
                            .text(self.name.clone())
                            .margin((0., 0., 12., 0.))
                            .max_lines(1)
                            .font_size(13.)
                            .font_weight(FontWeight::BOLD)
                            .color(if self.selected { WHITE } else { MUTED })
                            .on_sized(move |e: Event<SizedEventData>| {
                                label_width.set_if_modified(e.area.width());
                            }),
                    )
                    .maybe_child(self.selected.then(|| {
                        // Keep the underline out of intrinsic tab sizing.
                        rect()
                            .position(Position::new_absolute().left(UNDERLINE_INSET).bottom(5.))
                            .width(Size::px(
                                (*label_width.read() - 2. * UNDERLINE_INSET).max(0.),
                            ))
                            .height(Size::px(3.))
                            .corner_radius(1.5)
                            .background(self.accent)
                    })),
            )
            .on_press(move |_| model.write().news_tab = index)
    }

    fn render_key(&self) -> DiffKey {
        DiffKey::from(&self.index)
    }
}

fn news_link(row: Rect, url: Option<&str>) -> Element {
    if let Some(url) = url {
        let url = url.to_owned();
        return row
            .a11y_role(AccessibilityRole::Link)
            .cursor(freya::winit::window::CursorIcon::Pointer)
            .on_press(move |_| {
                #[cfg(target_os = "windows")]
                super::native_windows::open_external_url(&url);
                #[cfg(not(target_os = "windows"))]
                Platform::get().open_url(url.clone());
            })
            .into_element();
    }
    row.into_element()
}

fn news_width(width: f32) -> f32 {
    let stage = width - 2. * ROOT_PAD - ROOT_GAP - RAIL_WIDTH;
    (stage - FOOTER_LEFT - FOOTER_RIGHT - 16. - CONFIRMATION_WIDTH)
        .clamp(220., NEWS_PANEL_MAX_WIDTH)
}
fn home(
    m: &Model,
    view: CatalogView,
    visible: &Overlay,
    width: f32,
    banner_ui: &BannerUi,
) -> impl IntoElement {
    let CatalogView {
        mut model,
        mut overlay,
        selection: mut catalog_game,
        expanded: mut catalog_expanded,
        ..
    } = view;
    let locale = m.preferences.locale;
    let modal_open = matches!(visible, Overlay::Settings(..) | Overlay::AddExisting);
    let actions_open = matches!(visible, Overlay::GameActions);
    let group = group_for(m).unwrap_or_default();
    let title = if group.is_empty() {
        Text::LauncherTitle.get(locale)
    } else {
        game_title(locale, &group)
    };
    let current = m.snapshot_is_current();
    let own_backdrop = selected_media(m)
        .and_then(|media| media.background.clone())
        .or_else(|| {
            m.selected
                .as_ref()
                .and_then(|path| m.home_media.get(path))
                .cloned()
        });
    let backdrop = own_backdrop.or_else(|| {
        (m.checking || m.busy)
            .then(|| m.previous_home_media.clone())
            .flatten()
    });
    let visible_art = backdrop.is_some();
    let mut screen = rect()
        .width(Size::fill())
        .height(Size::fill())
        .background(fallback_fill(group == "Endfield"));
    if let Some(art) = backdrop {
        screen = screen.child(
            ImageViewer::new(art)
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
            .height(Size::px(190.))
            .background(
                LinearGradient::new()
                    .angle(0.)
                    .stop(((24, 23, 26, 0), 0.))
                    .stop(((24, 23, 26, 62), 55.))
                    .stop(((24, 23, 26, 138), 100.)),
            ),
    );
    let channel = m.selected.as_ref().map(|path| {
        let value = install_channel(m, path);
        channel_caption(&value)
    });
    if !visible_art {
        screen = screen.child(
            rect()
                .position(Position::new_absolute().top(48.).left(38.))
                .width(Size::percent(48.))
                .spacing(6.)
                .child(
                    label()
                        .text(title.to_owned())
                        .font_size(if group == "Endfield" { 42. } else { 34. })
                        .font_weight(FontWeight::BOLD)
                        .color(WHITE),
                )
                .maybe_child(
                    channel
                        .as_ref()
                        .map(|channel| label().text(channel.clone()).font_size(14.).color(MUTED)),
                ),
        );
    }
    if fixture() {
        screen = screen.child(
            rect()
                .position(Position::new_absolute().top(168.).left(38.))
                .padding((4., 8.))
                .corner_radius(6.)
                .background((24, 23, 26, 185))
                .border(hairline(0.5))
                .child(
                    label()
                        .text(Text::Fixture.get(locale))
                        .font_size(11.)
                        .color(WHITE),
                ),
        );
    }
    let left_width = news_width(width);
    let selected = m.selected.clone();
    let primary = m
        .snapshot
        .as_ref()
        .filter(|_| current)
        .map(Snapshot::primary);
    let busy_status = if m.busy {
        m.running
            .map(|action| action_status(locale, action))
            .unwrap_or(Text::CheckingInstall.get(locale))
    } else if m.checking {
        Text::CheckingInstall.get(locale)
    } else {
        Text::Ready.get(locale)
    };
    let failed_lane = m
        .lanes
        .iter()
        .any(|lane| matches!(lane.status, LaneStatus::Failed(_)));
    let (accent, hover) = colors(group == "Endfield");
    if let Some(news) = news_card(
        m,
        model,
        left_width,
        accent,
        !modal_open && !actions_open && m.confirmation.is_none(),
        banner_ui,
    ) {
        screen = screen.child(
            rect()
                .position(
                    Position::new_absolute()
                        .bottom(FOOTER_BOTTOM)
                        .left(FOOTER_LEFT),
                )
                .child(news),
        );
    }
    let action_area = rect()
        .position(
            Position::new_absolute()
                .bottom(FOOTER_BOTTOM)
                .right(FOOTER_RIGHT),
        )
        .spacing(12.)
        .cross_align(Alignment::End);
    let mut area = if actions_open {
        action_area.layer(35)
    } else {
        action_area
    };
    let confirming = m.confirmation.is_some();
    let in_progress = !confirming && !modal_open && (m.busy || m.checking);
    // Render mutually exclusive lifecycle state directly inside the single merged pill
    // (left primary action hitbox + right embedded circular menu trigger).
    let pill_element: Element = if let Some(confirm) = &m.confirmation {
        let action = confirm.action;
        let label_text = match action {
            Action::Update => Text::ConfirmUpdate.get(locale),
            Action::Recover => Text::ConfirmResume.get(locale),
            Action::Repair => Text::ConfirmRepair.get(locale),
            _ => Text::ConfirmAction.get(locale),
        };
        let mut details = Vec::new();
        if let Some(plan) = &confirm.plan {
            details.push(format!("{} → {}", plan.from_version, plan.target_version));
            details.push(format!(
                "{}: {}",
                Text::DownloadSize.get(locale),
                plan.declared_transfer_bytes
                    .map(byte_label)
                    .unwrap_or_else(|| Text::Unknown.get(locale).into())
            ));
            details.push(format!(
                "{}: {}",
                Text::AvailableSpace.get(locale),
                plan.available_install_bytes
                    .map(byte_label)
                    .unwrap_or_else(|| Text::Unknown.get(locale).into())
            ));
            details.push(Text::UpdateWillModify.get(locale).to_owned());
        } else {
            details.push(Text::RepairWillModify.get(locale).to_owned());
        }
        let confirm_pill = action_pill(label_text, !m.busy && !modal_open, accent, hover)
            .on_press(move |_| perform(model, action));
        TooltipContainer::new(Tooltip::new_text(details.join("\n")))
            .child(
                rect()
                    .width(Size::Inner)
                    .height(Size::px(CTA_HEIGHT))
                    .child(confirm_pill),
            )
            .into_element()
    } else if modal_open {
        action_pill(
            if current {
                primary
                    .map(|action| action_text(locale, action))
                    .unwrap_or(Text::ChooseGame.get(locale))
            } else {
                Text::ChooseGame.get(locale)
            },
            false,
            accent,
            hover,
        )
        .into_element()
    } else if m.busy || m.checking {
        let mut inner = rect()
            .width(Size::fill())
            .height(Size::fill())
            .padding((0., 12., 0., 18.))
            .main_align(Alignment::Center)
            .cross_align(Alignment::Center)
            .spacing(4.)
            .child(
                rect()
                    .horizontal()
                    .width(Size::fill())
                    .cross_align(Alignment::Center)
                    .spacing(6.)
                    .child(
                        label()
                            .text(busy_status)
                            .font_size(if m.busy && !m.lanes.is_empty() {
                                13.
                            } else {
                                15.
                            })
                            .font_weight(FontWeight::BOLD)
                            .color(WHITE)
                            .max_lines(1),
                    )
                    .maybe_child((m.busy && !m.lanes.is_empty()).then(|| {
                        let readout = m
                            .lanes
                            .iter()
                            .find(|lane| matches!(lane.status, LaneStatus::Active))
                            .or_else(|| m.lanes.last())
                            .map(|lane| lane.label(locale))
                            .unwrap_or_default();
                        rect().width(Size::flex(1.)).child(
                            label()
                                .text(readout)
                                .font_size(11.)
                                .color(MUTED)
                                .max_lines(1)
                                .text_align(TextAlign::End),
                        )
                    })),
            );
        if m.busy && !m.lanes.is_empty() {
            let mut bars = rect().width(Size::fill()).spacing(2.);
            for lane in m.lanes.iter().take(3) {
                if let Some(pct) = lane.percent() {
                    bars = bars.child(
                        rect()
                            .width(Size::fill())
                            .height(Size::px(if m.lanes.len() == 1 { 5. } else { 3. }))
                            .corner_radius(2.)
                            .background((255, 255, 255, 48))
                            .overflow(Overflow::Clip)
                            .child(
                                rect()
                                    .width(Size::percent(pct))
                                    .height(Size::fill())
                                    .corner_radius(2.)
                                    .background(match lane.status {
                                        LaneStatus::Failed(_) => (235, 95, 85),
                                        _ => accent,
                                    }),
                            ),
                    );
                }
            }
            inner = inner.child(bars);
        }
        rect()
            .width(Size::fill())
            .height(Size::fill())
            .a11y_role(AccessibilityRole::Button)
            .a11y_alt(busy_status)
            .child(inner)
            .into_element()
    } else if !current {
        if let Some(path) = selected {
            action_pill(Text::Recheck.get(locale), true, accent, hover)
                .on_press(move |_| choose_install(overlay, model, path.clone()))
                .into_element()
        } else {
            action_pill(Text::ChooseGame.get(locale), true, accent, hover)
                .on_press(move |_| *overlay.write() = Overlay::Catalog)
                .into_element()
        }
    } else {
        match primary.unwrap_or(Primary::Retry) {
            Primary::Launch => intent_pill(locale, Primary::Launch, accent, hover)
                .on_press(move |_| perform(model, Action::Launch))
                .into_element(),
            Primary::PreviewUpdate => intent_pill(locale, Primary::PreviewUpdate, accent, hover)
                .on_press(move |_| perform(model, Action::UpdatePreview))
                .into_element(),
            Primary::ResumePatch => intent_pill(locale, Primary::ResumePatch, accent, hover)
                .on_press(move |_| ask_operation(model, Action::Recover))
                .into_element(),
            Primary::ResumeUpdate => intent_pill(locale, Primary::ResumeUpdate, accent, hover)
                .on_press(move |_| ask_operation(model, Action::Update))
                .into_element(),
            Primary::ResumeRepair => intent_pill(locale, Primary::ResumeRepair, accent, hover)
                .on_press(move |_| ask_operation(model, Action::Repair))
                .into_element(),
            Primary::Retry => action_pill(Text::Recheck.get(locale), true, accent, hover)
                .on_press(move |_| {
                    let path = model.peek().selected.clone();
                    if let Some(path) = path {
                        choose_install(overlay, model, path);
                    }
                })
                .into_element(),
            Primary::Blocked => action_pill(Text::Details.get(locale), true, accent, hover)
                .on_press(move |_| *overlay.write() = Overlay::GameActions)
                .into_element(),
        }
    };
    if actions_open && !m.busy && !confirming {
        let refresh_path = m.selected.clone();
        let snapshot = m.snapshot.as_ref().filter(|_| current);
        let actions_enabled = current && !m.checking;
        let repair_enabled = actions_enabled
            && matches!(
                primary,
                Some(Primary::Launch | Primary::PreviewUpdate | Primary::ResumeRepair)
            );
        let group_id = GameId::new(group.to_ascii_lowercase());
        let mut menu = glass()
            .width(Size::px(220.))
            .padding(8.)
            .spacing(2.)
            .corner_radius(14.)
            .background((24, 23, 26, 245))
            .backdrop_blur(6.)
            .child(
                menu_item(
                    Text::RefreshShortcut.get(locale),
                    refresh_path.is_some() && !m.checking,
                )
                .on_press(move |_| {
                    if let Some(path) = refresh_path.clone() {
                        choose_install(overlay, model, path);
                    }
                }),
            )
            .child(
                menu_item(Text::VerifyFiles.get(locale), actions_enabled).on_press(move |_| {
                    *overlay.write() = Overlay::None;
                    perform(model, Action::Verify);
                }),
            )
            .child(
                menu_item(Text::RepairFiles.get(locale), repair_enabled).on_press(move |_| {
                    *overlay.write() = Overlay::None;
                    ask_operation(model, Action::Repair);
                }),
            )
            .child(
                rect()
                    .width(Size::fill())
                    .height(Size::px(1.))
                    .background((255, 255, 255, 22)),
            )
            .child(
                rect()
                    .width(Size::fill())
                    .padding((6., 4.))
                    .spacing(2.)
                    .child(
                        label()
                            .text(Text::ManageGame.get(locale))
                            .font_size(16.)
                            .font_weight(FontWeight::BOLD),
                    )
                    .child(
                        label()
                            .text(Text::InstallLocation.get(locale))
                            .font_size(11.5)
                            .color(MUTED),
                    )
                    .child(
                        label()
                            .text(
                                m.selected
                                    .as_ref()
                                    .map(|path| path.to_string_lossy().into_owned())
                                    .unwrap_or_default(),
                            )
                            .font_size(11.5)
                            .color(WHITE),
                    )
                    .child(
                        label()
                            .text(
                                channel
                                    .clone()
                                    .unwrap_or_else(|| Text::UnknownChannel.get(locale).into()),
                            )
                            .font_size(11.5)
                            .color(MUTED),
                    ),
            )
            .child(
                menu_item(Text::ManageInCatalog.get(locale), true).on_press(move |_| {
                    if !catalog::targets(&group_id).is_empty() {
                        catalog_game.set(group_id.clone());
                    }
                    catalog_expanded.set(true);
                    *overlay.write() = Overlay::Catalog;
                }),
            );
        if let Some(s) = snapshot {
            menu = menu.child(metric(Text::InstalledVersion.get(locale), {
                s.local
                    .version
                    .clone()
                    .unwrap_or_else(|| Text::Unknown.get(locale).into())
            }));
            let installed = s.local.version.as_deref();
            let release = s.update.as_ref().ok().map(|r| r.version.as_str());
            let target = release.filter(|v| Some(*v) != installed);
            let offline_release = s.update.is_err();
            let release_checked =
                !offline_release && release.is_some_and(|version| Some(version) == installed);
            if matches!(primary, Some(Primary::Launch)) && release_checked {
                menu = menu.child(
                    rect().padding((4., 8.)).child(
                        label()
                            .text(Text::Ready.get(locale))
                            .font_size(11.5)
                            .color(MUTED),
                    ),
                );
                menu = menu.child(
                    rect().padding((4., 8.)).child(
                        label()
                            .text(Text::ReleaseChecked.get(locale))
                            .font_size(11.5)
                            .color(MUTED),
                    ),
                );
            }
            if target.is_some() || offline_release {
                let mut version_info = rect().width(Size::fill()).padding((6., 10.)).spacing(2.);
                if let Some(target) = target {
                    let is_update = primary == Some(Primary::PreviewUpdate);
                    version_info = version_info.child(
                        label()
                            .text(if is_update {
                                Text::UpdateTarget.with(locale, target)
                            } else {
                                format!("{}: {target}", Text::ReleaseVersion.get(locale))
                            })
                            .font_size(12.5)
                            .font_weight(FontWeight::BOLD)
                            .color(if is_update { accent } else { WHITE }),
                    );
                }
                if offline_release {
                    version_info = version_info.child(
                        label()
                            .text(Text::UpdateOffline.get(locale))
                            .font_size(11.)
                            .color(MUTED)
                            .max_lines(2),
                    );
                }
                menu = menu
                    .child(
                        rect()
                            .width(Size::fill())
                            .height(Size::px(1.))
                            .background((255, 255, 255, 22)),
                    )
                    .child(version_info);
            }
            if let Err(error) = &s.preflight {
                menu = menu.child(diagnostic(locale, Text::PreflightFailed, error));
            }
            if let Some(state) = s
                .launch_state
                .as_ref()
                .filter(|state| state.recovery == griffr_core::LaunchRecovery::NeedsAttention)
            {
                menu = menu.child(
                    rect().padding((4., 8.)).child(
                        label()
                            .text(
                                Text::InstallPending.with(
                                    locale,
                                    state
                                        .pending_target
                                        .as_ref()
                                        .map(|v| Text::TargetVersionSuffix.with(locale, v))
                                        .unwrap_or_default(),
                                ),
                            )
                            .font_size(12.)
                            .color(MUTED),
                    ),
                );
            }
        }
        if let Some(remove_path) = m.selected.clone() {
            menu = menu
                .child(
                    rect()
                        .width(Size::fill())
                        .height(Size::px(1.))
                        .background((255, 255, 255, 22)),
                )
                .child(
                    menu_item(
                        Text::RemoveInstall.get(locale),
                        !m.checking && m.paths.iter().any(|path| path == &remove_path),
                    )
                    .on_press(move |_| {
                        model.write().forget_entry(&remove_path);
                        if !model.peek().paths.iter().any(|path| path == &remove_path) {
                            *overlay.write() = Overlay::None;
                        }
                    }),
                );
        }
        if let Some(error) = &m.error {
            menu = menu.child(diagnostic(locale, Text::OperationFailed, error));
        }
        if let Some((issues, repaired)) = m.integrity {
            menu = menu.child(
                rect().padding((4., 8.)).child(
                    label()
                        .text(if repaired {
                            Text::RepairResult.with(locale, issues)
                        } else {
                            Text::VerifyResult.with(locale, issues)
                        })
                        .font_size(12.)
                        .color(WHITE),
                ),
            );
        }
        if failed_lane {
            let mut lanes = rect().width(Size::fill()).padding((4., 8.)).spacing(6.);
            for lane in &m.lanes {
                lanes = lanes.child(progress(locale, lane, accent));
            }
            menu = menu.child(lanes);
        }
        // Anchor compactly above the right-embedded menu trigger (never a full-screen modal).
        screen = screen.child(
            rect()
                .position(
                    Position::new_absolute()
                        .bottom(FOOTER_BOTTOM + CTA_HEIGHT + 8.)
                        .right(FOOTER_RIGHT),
                )
                .layer(Layer::OverlayLevel(2))
                .child(menu),
        );
    }
    let menu_label = if confirming {
        Text::Cancel.get(locale)
    } else if actions_open {
        Text::CloseGameSettings.get(locale)
    } else if m.selected.is_some() {
        Text::ManageGame.get(locale)
    } else {
        Text::GameSettings.get(locale)
    };
    let menu_enabled = if confirming {
        !m.busy && !modal_open
    } else {
        m.selected.is_some() && !m.busy && !m.checking && !modal_open
    };
    let outer_bg = if in_progress {
        (24, 23, 26, 224)
    } else if modal_open || (confirming && m.busy) {
        (160, 160, 160, 255)
    } else {
        (accent.0, accent.1, accent.2, 255)
    };
    let menu_bg = if in_progress {
        (255, 255, 255, 18)
    } else {
        (24, 23, 26, 199) // #18171ac7 (bg-[rgb(24,23,26)]/[0.78])
    };
    let menu_hover = if in_progress {
        (255, 255, 255, 30)
    } else {
        (24, 23, 26, 224)
    };
    let mut merged_pill = rect()
        .horizontal()
        .content(if in_progress {
            Content::Flex
        } else {
            Content::Normal
        })
        .width(if in_progress {
            Size::px(276.)
        } else {
            Size::Inner
        })
        .height(Size::px(CTA_HEIGHT))
        .corner_radius(CTA_HEIGHT / 2.)
        .background(outer_bg)
        .shadow((0., 3., 10., 0., (0, 0, 0, 140)))
        .overflow(Overflow::Clip)
        .cross_align(Alignment::Center);
    if in_progress {
        merged_pill = merged_pill.border(hairline(0.5));
    }
    let menu_trigger = rect()
        .width(Size::px(CTA_HEIGHT))
        .height(Size::px(CTA_HEIGHT))
        .padding(MENU_INSET)
        .center()
        .child(
            TooltipContainer::new(Tooltip::new_text(menu_label)).child(
                Button::new()
                    .flat()
                    .width(Size::px(MENU_EMBEDDED_DIAMETER))
                    .height(Size::px(MENU_EMBEDDED_DIAMETER))
                    .padding(0.)
                    .corner_radius(MENU_EMBEDDED_DIAMETER / 2.)
                    .background(menu_bg)
                    .hover_background(menu_hover)
                    .enabled(menu_enabled)
                    .child(
                        centered_glyph(if confirming || actions_open {
                            icon_sized(CLOSE_ICON, menu_label, 22.)
                        } else {
                            icon_sized(MENU_ICON, menu_label, MENU_GLYPH_BOX)
                        })
                        .a11y_role(AccessibilityRole::Image)
                        .a11y_alt(menu_label),
                    )
                    .on_press(move |e: Event<PressEventData>| {
                        e.stop_propagation();
                        if model.peek().confirmation.is_some() {
                            model.write().confirmation = None;
                        } else {
                            let was = matches!(*overlay.peek(), Overlay::GameActions);
                            *overlay.write() = if was {
                                Overlay::None
                            } else {
                                Overlay::GameActions
                            };
                        }
                    }),
            ),
        );
    let primary_slot = rect()
        .width(if in_progress {
            Size::flex(1.)
        } else {
            Size::Inner
        })
        .height(Size::px(CTA_HEIGHT))
        .child(pill_element);
    area = area.child(merged_pill.child(primary_slot).child(menu_trigger));
    screen = screen.child(area);

    screen
}
const RAIL_WIDTH: f32 = 88.;
/// Official footer & news card proportions (1.5x DPI: 600x146 -> 900x219).
const FOOTER_LEFT: f32 = 40.;
const FOOTER_RIGHT: f32 = 60.;
const FOOTER_BOTTOM: f32 = 40.;
const NEWS_HEIGHT: f32 = 146.;
const NEWS_BANNER_WIDTH: f32 = 260.;
const NEWS_BANNER_MIN_PANEL_WIDTH: f32 = 440.;
const BANNER_AUTOPLAY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
const BANNER_ARROW_WIDTH: f32 = 26.;
const BANNER_ARROW_HEIGHT: f32 = 36.;
const BANNER_ARROW_ZONE_WIDTH: f32 = 50.;
const BANNER_PAGINATION_ZONE_HEIGHT: f32 = 32.;
const BANNER_INDICATOR_RIGHT: f32 = 10.;
const BANNER_INDICATOR_BOTTOM: f32 = 9.;
const BANNER_INDICATOR_HIT: f32 = 14.;
const BANNER_INDICATOR_PAD_X: f32 = 2.;
const BANNER_INDICATOR_PAD_Y: f32 = 5.;
const NEWS_PANEL_MAX_WIDTH: f32 = 600.;
const NEWS_TABS_HEIGHT: f32 = 40.;
const NEWS_ROW_HEIGHT: f32 = 30.;
const CTA_WIDTH: f32 = 220.;
const CTA_HEIGHT: f32 = 60.;
const CTA_ICON_SIZE: f32 = 24.;
const CTA_ICON_LEFT: f32 = CTA_HEIGHT / 2. - CTA_ICON_SIZE / 2.;
const CTA_TEXT_GAP: f32 = 10.;
const CTA_TEXT_PAD_RIGHT: f32 = 12.;
const MENU_INSET: f32 = 4.;
const MENU_EMBEDDED_DIAMETER: f32 = CTA_HEIGHT - 2. * MENU_INSET;
const MENU_GLYPH_BOX: f32 = 18. * 24. / 14.;
const ACTION_ROW_WIDTH: f32 = 220.;
const CONFIRMATION_WIDTH: f32 = 310.;
/// Reference All Games vertical cover strip proportions.
const CATALOG_CARD_SELECTED: f32 = 162.;
const CATALOG_CARD_IDLE: f32 = 130.;
const MIN_ICON: &[u8] = include_bytes!("../assets/chrome/minimize.svg");
const MAX_ICON: &[u8] = include_bytes!("../assets/chrome/maximize.svg");
const RESTORE_ICON: &[u8] = include_bytes!("../assets/chrome/restore.svg");
const CLOSE_ICON: &[u8] = include_bytes!("../assets/chrome/close.svg");
const LIBRARY_ICON: &[u8] = include_bytes!("../assets/chrome/library.svg");
const SETTINGS_ICON: &[u8] = include_bytes!("../assets/chrome/settings.svg");
const MENU_ICON: &[u8] = include_bytes!("../assets/chrome/menu.svg");
const PLAY_ICON: &[u8] = include_bytes!("../assets/chrome/play.svg");
const DOWNLOAD_ICON: &[u8] = include_bytes!("../assets/chrome/download.svg");
const CHEVRON_ICON: &[u8] = include_bytes!("../assets/chrome/chevron.svg");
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
    locale: MediaLocale,
    window_width: f32,
    maximized: bool,
    close_enabled: bool,
    caption_enabled: bool,
    settings_allowed: bool,
    overlay: State<Overlay>,
) -> impl IntoElement {
    let top = if maximized { INSET } else { SHADOW_TOP + INSET };
    let right = if maximized {
        INSET
    } else {
        SHADOW_RIGHT + INSET
    };
    rect()
        // Freya 0.5.4 does not refresh accessibility bounds for layout-only
        // changes. Recreate only this right-anchored subtree when its
        // logical x position or maximize margin changes, keeping semantic nodes otherwise.
        .key((
            "launcher-window-controls",
            window_width.to_bits(),
            maximized,
        ))
        .position(Position::new_global().top(top).right(right))
        .layer(30)
        .horizontal()
        .spacing(CAPTION_GAP)
        .child(
            TooltipContainer::new(Tooltip::new_text(
                Text::LauncherSettingsShortcut.get(locale),
            ))
            .child(chrome_button(
                SETTINGS_ICON,
                Text::LauncherSettings.get(locale),
                16.,
                caption_enabled && close_enabled && settings_allowed,
                false,
                move |_| open_settings(overlay, SettingsPage::Launcher),
            )),
        )
        .child(
            TooltipContainer::new(Tooltip::new_text(Text::Minimize.get(locale))).child(
                chrome_button(
                    MIN_ICON,
                    Text::Minimize.get(locale),
                    14.,
                    caption_enabled,
                    false,
                    |_| {
                        Platform::get()
                            .with_window(Platform::window_id(), |w| w.set_minimized(true))
                    },
                ),
            ),
        )
        .child(
            TooltipContainer::new(Tooltip::new_text(if maximized {
                Text::Restore.get(locale)
            } else {
                Text::Maximize.get(locale)
            }))
            .child(chrome_button(
                if maximized { RESTORE_ICON } else { MAX_ICON },
                if maximized {
                    Text::Restore.get(locale)
                } else {
                    Text::Maximize.get(locale)
                },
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
            TooltipContainer::new(Tooltip::new_text(Text::Close.get(locale))).child(chrome_button(
                CLOSE_ICON,
                Text::Close.get(locale),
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
fn resize_regions_with_margins(
    w: f32,
    h: f32,
    top: f32,
    right: f32,
    bottom: f32,
    left: f32,
) -> [(ResizeDirection, Position, f32, f32); 8] {
    use ResizeDirection::*;
    let edge = 5.;
    let corner = 12.;
    [
        (
            North,
            Position::new_global().top(top).left(left + corner),
            (w - 2. * corner).max(0.),
            edge,
        ),
        (
            South,
            Position::new_global().bottom(bottom).left(left + corner),
            (w - 2. * corner).max(0.),
            edge,
        ),
        (
            West,
            Position::new_global().left(left).top(top + corner),
            edge,
            (h - 2. * corner).max(0.),
        ),
        (
            East,
            Position::new_global().right(right).top(top + corner),
            edge,
            (h - 2. * corner).max(0.),
        ),
        (
            NorthWest,
            Position::new_global().top(top).left(left),
            corner,
            corner,
        ),
        (
            NorthEast,
            Position::new_global().top(top).right(right),
            corner,
            corner,
        ),
        (
            SouthWest,
            Position::new_global().bottom(bottom).left(left),
            corner,
            corner,
        ),
        (
            SouthEast,
            Position::new_global().bottom(bottom).right(right),
            corner,
            corner,
        ),
    ]
}
#[cfg(test)]
fn resize_regions(w: f32, h: f32) -> [(ResizeDirection, Position, f32, f32); 8] {
    resize_regions_with_margins(w, h, 0., 0., 0., 0.)
}
fn grouped_paths(m: &Model) -> BTreeMap<String, Vec<PathBuf>> {
    let locale = m.preferences.locale;
    let mut groups = BTreeMap::<String, Vec<PathBuf>>::new();
    for p in &m.paths {
        if let Some(game) = m
            .locals
            .get(p)
            .and_then(Option::as_ref)
            .and_then(|local| local.game.as_deref())
        {
            let name = match game {
                "arknights" => "Arknights",
                "endfield" => "Endfield",
                other => other,
            };
            groups.entry(name.to_owned()).or_default().push(p.clone());
            continue;
        }
        let label = m
            .labels
            .get(p)
            .map(String::as_str)
            .unwrap_or(Text::UnknownInstall.get(locale));
        let (name, _) = label.split_once(" · ").unwrap_or((label, ""));
        groups.entry(name.to_owned()).or_default().push(p.clone());
    }
    groups
}
fn game_icon(m: &Model, name: &str, px: f32) -> Element {
    let locale = m.preferences.locale;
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
        .a11y_alt(game_title(locale, name).to_owned())
        .center();
    if let Some(path) = m.icons.get(key) {
        frame
            .child(
                ImageViewer::new(path.clone())
                    .width(Size::fill())
                    .height(Size::fill())
                    .image_cover(ImageCover::Center)
                    .a11y_alt(game_title(locale, name).to_owned()),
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
                    .a11y_alt(game_title(locale, name).to_owned()),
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
        match channel {
            "Bilibili" | "CN · Bilibili" => Self::Bilibili,
            "Hypergryph" | "CN · Official" => Self::Hypergryph,
            "Gryphline" | "Global · Official" => Self::Gryphline,
            "Epic" | "Epic Games" | "Gryphline · Epic Games" | "Global · Epic" => Self::Epic,
            "Google Play" | "Gryphline · Google Play" | "Global · Google Play" => {
                Self::GooglePlay
            }
            s if s == "Yostar"
                || s == "YoStar"
                || s.starts_with("Yostar · ")
                || s.starts_with("YoStar · ")
                || s.ends_with(" · YoStar")
                || s.ends_with(" · Yostar") =>
            {
                Self::Yostar
            }
            _ => Self::Unknown,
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
                let channel = install_channel(m, &path);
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

fn install_channel(m: &Model, path: &std::path::Path) -> String {
    m.checking_local
        .as_ref()
        .filter(|local| local.path == path)
        .or_else(|| m.locals.get(path).and_then(Option::as_ref))
        .map(LocalDisplay::display_channel)
        .or_else(|| {
            m.labels
                .get(path)
                .and_then(|label| label.split_once(" · "))
                .map(|(_, channel)| channel.to_owned())
        })
        .unwrap_or_else(|| Text::UnknownChannel.get(m.preferences.locale).into())
}

fn channel_caption(channel: &str) -> String {
    match channel {
        "Bilibili" | "CN · Bilibili" => "Bilibili".into(),
        "Hypergryph" | "CN · Official" => "Hypergryph".into(),
        "Gryphline" | "Global · Official" => "Gryphline".into(),
        "Epic" | "Epic Games" | "Gryphline · Epic Games" | "Global · Epic" => {
            "Gryphline · Epic Games".into()
        }
        "Google Play" | "Gryphline · Google Play" | "Global · Google Play" => {
            "Gryphline · Google Play".into()
        }
        other => match other.split_once(" · ") {
            Some(("EN" | "en", "YoStar" | "Yostar")) => "Yostar · EN".into(),
            Some(("JP" | "jp", "YoStar" | "Yostar")) => "Yostar · JP".into(),
            Some(("KR" | "kr", "YoStar" | "Yostar")) => "Yostar · KR".into(),
            Some(("CN" | "Global" | "EN" | "JP" | "KR", rest)) => rest.to_owned(),
            _ => other.to_owned(),
        },
    }
}
fn channel_badge(install: &RailInstall) -> Element {
    let badge = install.badge;
    let accessible_name = channel_caption(&install.channel);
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
                ImageViewer::new((accessible_name.clone(), bytes))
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
fn rail_tooltip(
    enabled: bool,
    text: impl Into<String>,
    position: AttachedPosition,
    child: Rect,
) -> Element {
    if enabled {
        TooltipContainer::new(Tooltip::new_text(text.into()))
            .position(position)
            .child(child)
            .into_element()
    } else {
        child.into_element()
    }
}
fn game_rail(
    m: &Model,
    model: State<Model>,
    mut overlay: State<Overlay>,
    visible: &Overlay,
    mut catalog_game: State<GameId>,
    rail_height: f32,
    square: bool,
) -> impl IntoElement {
    let locale = m.preferences.locale;
    let modal_open = matches!(
        visible,
        Overlay::Settings(..) | Overlay::AddExisting | Overlay::GameActions
    );
    let interactive = !m.busy && !modal_open && m.confirmation.is_none();
    let installs = rail_installs(m);
    let group_height = (installs.len() as f32 * 68. - 10.).max(0.);
    let viewport_height = group_height.min((rail_height - 168.).max(0.));
    let mut items = rect().width(Size::fill()).spacing(10.).center();
    for (index, install) in installs.iter().enumerate() {
        let active = m.selected.as_ref() == Some(&install.path) && matches!(visible, Overlay::None);
        let same_channel =
            |other: &&RailInstall| other.game == install.game && other.channel == install.channel;
        let path = install.path.clone();
        let title = game_title(locale, &install.game).to_owned();
        let art = game_icon(m, &install.game, 48.);
        let mut tooltip = format!("{title} · {}", channel_caption(&install.channel));
        if installs.iter().filter(same_channel).count() > 1 {
            let ordinal = installs[..index].iter().filter(same_channel).count() + 1;
            tooltip = format!("{tooltip} ({ordinal})");
        }
        let tile = rect()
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
                    .enabled(interactive)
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
                            .a11y_alt(tooltip.clone())
                            .center()
                            .child(art)
                            .child(channel_badge(install)),
                    )
                    .on_press(move |_| {
                        if model.peek().selected.as_ref() == Some(&path) {
                            *overlay.write() = Overlay::None;
                        } else {
                            choose_install(overlay, model, path.clone());
                        }
                    }),
            );
        items = items.child(rail_tooltip(
            interactive,
            tooltip,
            AttachedPosition::Right,
            tile,
        ));
    }
    let rail = rect()
        .width(Size::px(RAIL_WIDTH))
        .height(Size::fill())
        .padding((20., 6.))
        .spacing(12.)
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .corner_radius(if square { 0. } else { STAGE_RADIUS })
        .background(if square {
            (24, 23, 26, 255)
        } else {
            (24, 23, 26, 230)
        });
    let rail = if square {
        rail.border(
            Border::new()
                .width(BorderWidth {
                    top: 0.,
                    right: 1.,
                    bottom: 0.,
                    left: 0.,
                })
                .fill((255, 255, 255, 26))
                .alignment(BorderAlignment::Inner),
        )
    } else {
        rail.border(hairline(1.))
            .shadow((0., 2., 8., 0., (0, 0, 0, 115)))
    };
    rail.child(
        rect()
            .width(Size::fill())
            .height(Size::px(52.))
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
            .child(
                ScrollView::new()
                    .height(Size::px(viewport_height))
                    .child(items),
            ),
    )
    .child(rail_tooltip(
        interactive,
        Text::AllGames.get(locale),
        AttachedPosition::Bottom,
        rect()
            .width(Size::px(52.))
            .height(Size::px(52.))
            .corner_radius(8.)
            .border(
                Border::new()
                    .width(2.)
                    .fill(
                        if matches!(visible, Overlay::Catalog | Overlay::AddExisting) {
                            (255, 255, 255, 191)
                        } else {
                            (255, 255, 255, 0)
                        },
                    )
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
                    .enabled(interactive)
                    .background((255, 255, 255, 0))
                    .hover_background((255, 255, 255, 36))
                    .child(centered_glyph(icon_sized(
                        LIBRARY_ICON,
                        Text::AllGames.get(locale),
                        24.,
                    )))
                    .on_press(move |_| {
                        *overlay.write() = if matches!(*overlay.peek(), Overlay::Catalog)
                            && model.peek().selected.is_some()
                        {
                            Overlay::None
                        } else {
                            if let Some(group) = group_for(&model.peek()) {
                                let game = GameId::new(group.to_ascii_lowercase());
                                if !catalog::targets(&game).is_empty() {
                                    catalog_game.set(game);
                                }
                            }
                            Overlay::Catalog
                        };
                    }),
            ),
    ))
}
fn add_existing(
    m: &Model,
    model: State<Model>,
    mut overlay: State<Overlay>,
    draft: State<String>,
) -> Rect {
    let locale = m.preferences.locale;
    let available = !m.checking && !m.busy;
    let locate = move |value: String| {
        if !value.trim().is_empty() && !model.peek().checking {
            register_installation(model, PathBuf::from(value.trim()), move || {
                if matches!(*overlay.peek(), Overlay::AddExisting) {
                    overlay.set(Overlay::None);
                }
            });
        }
    };
    rect()
        .width(Size::fill())
        .height(Size::fill())
        .padding(22.)
        .content(Content::Flex)
        .spacing(14.)
        .child(modal_header(locale, Text::AddExisting.get(locale), overlay))
        .child(
            label()
                .text(Text::AddExistingHelp.get(locale))
                .font_size(13.)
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
                            .placeholder(Text::GameFolder.get(locale))
                            .on_submit(locate),
                    ),
                )
                .child(browse_folder(locale, draft, available)),
        )
        .child(
            utility(
                Text::Locate.get(locale),
                available && !draft.read().trim().is_empty(),
            )
            .on_press(move |_| locate(draft.peek().clone())),
        )
        .maybe_child(m.checking.then(|| {
            label()
                .text(Text::ReadingInstall.get(locale))
                .font_size(13.)
                .color(MUTED)
        }))
        .maybe_child(
            m.registration_error
                .as_ref()
                .map(|error| diagnostic(locale, Text::ReadGameFailed, error)),
        )
}

fn browse_folder(locale: MediaLocale, mut draft: State<String>, enabled: bool) -> Button {
    utility(Text::Browse.get(locale), enabled).on_press(move |_| {
        spawn_in_window(async move {
            if let Some(folder) = rfd::AsyncFileDialog::new()
                .set_title(Text::GameFolder.get(locale))
                .pick_folder()
                .await
            {
                draft.set(folder.path().to_string_lossy().into_owned());
            }
        });
    })
}

fn modal_backdrop(
    overlay: State<Overlay>,
    top: f32,
    left: f32,
    width: f32,
    height: f32,
    square: bool,
) -> Rect {
    rect()
        .position(Position::new_global().top(top).left(left))
        .width(Size::px(width))
        .height(Size::px(height))
        .corner_radius(if square { 0. } else { ROOT_RADIUS })
        .layer(40)
        .backdrop_blur(10.)
        .background((0, 0, 0, 98))
        .on_press(move |_| dismiss_overlay(overlay))
}
fn modal_frame(
    locale: MediaLocale,
    origin_x: f32,
    origin_y: f32,
    w: f32,
    h: f32,
    width: f32,
    height: f32,
) -> Rect {
    rect()
        .position(
            Position::new_global()
                .top(origin_y + (h - height) / 2.)
                .left(origin_x + (w - width) / 2.),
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
        .a11y_alt(Text::LauncherDialog.get(locale))
}
fn modal_header(locale: MediaLocale, title: &str, overlay: State<Overlay>) -> Rect {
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
                .child(icon(CLOSE_ICON, Text::Close.get(locale)))
                .on_press(move |_| dismiss_overlay(overlay)),
        )
}
fn game_group(game: &GameId) -> &str {
    match game.as_str() {
        "endfield" => "Endfield",
        "arknights" => "Arknights",
        other => other,
    }
}

fn catalog_stage_art(m: &Model, game: &GameId) -> Rect {
    let mut stage = rect()
        .width(Size::fill())
        .height(Size::fill())
        .background(fallback_fill(game == &GameId::ENDFIELD));
    // Strictly use `get_game_image.bg` for the currently browsed game.
    // Never leak home `get_main_bg_image` from an unrelated installed game.
    if let Some(art) = m
        .catalog_artwork
        .get(game.as_str())
        .and_then(|entry| entry.background.as_ref())
    {
        stage = stage.child(
            ImageViewer::new(art.clone())
                .width(Size::fill())
                .height(Size::fill())
                .position(Position::new_absolute().top(0.).left(0.))
                .aspect_ratio(AspectRatio::Max)
                .image_cover(ImageCover::Center)
                .loading_placeholder(
                    rect()
                        .width(Size::fill())
                        .height(Size::fill())
                        .background(fallback_fill(game == &GameId::ENDFIELD)),
                ),
        );
    }
    stage
}

fn catalog_cover_art(
    m: &Model,
    id: &GameId,
    group: &str,
    selected: bool,
    locale: MediaLocale,
) -> Rect {
    let side = if selected {
        CATALOG_CARD_SELECTED
    } else {
        CATALOG_CARD_IDLE
    };
    let radius: f32 = if selected { 15. } else { 12. };
    let border_w: f32 = if selected { 3. } else { 1. };
    let border_color = if selected {
        (255, 255, 255, 255)
    } else {
        (255, 255, 255, 36)
    };
    let cover_image = m
        .catalog_artwork
        .get(id.as_str())
        .and_then(|entry| entry.cover.as_ref());
    // Draw the border as a padded outer frame so Freya's ImageViewer child
    // (painted on a higher layer than its parent) never covers the rounded border.
    let mut inner = rect()
        .width(Size::fill())
        .height(Size::fill())
        .corner_radius((radius - border_w).max(0.))
        .overflow(Overflow::Clip)
        .background(fallback_fill(id == &GameId::ENDFIELD));
    if let Some(path) = cover_image {
        inner = inner.child(
            ImageViewer::new(path.clone())
                .width(Size::fill())
                .height(Size::fill())
                .position(Position::new_absolute().top(0.).left(0.))
                .aspect_ratio(AspectRatio::Max)
                .image_cover(ImageCover::Center),
        );
    } else {
        let icon_px = if selected { 76. } else { 58. };
        inner = inner.child(
            rect()
                .width(Size::fill())
                .height(Size::fill())
                .main_align(Alignment::Center)
                .cross_align(Alignment::Center)
                .spacing(if selected { 10. } else { 8. })
                .padding(12.)
                .child(game_icon(m, group, icon_px))
                .child(
                    label()
                        .text(game_title(locale, group).to_owned())
                        .font_size(if selected { 13.5 } else { 11.5 })
                        .font_weight(FontWeight::BOLD)
                        .color(WHITE)
                        .max_lines(2)
                        .text_align(TextAlign::Center),
                ),
        );
    }
    rect()
        .width(Size::px(side))
        .height(Size::px(side))
        .padding(border_w)
        .corner_radius(radius)
        .background(border_color)
        .a11y_alt(game_title(locale, group).to_owned())
        .child(inner)
}

fn catalog_page(m: &Model, mut view: CatalogView, stage_height: f32, interactive: bool) -> Rect {
    let CatalogView {
        model,
        overlay,
        selection,
        expanded,
        install_draft,
        library_draft,
    } = &mut view;
    let mut selection = *selection;
    let mut expanded = *expanded;
    let install_draft = *install_draft;
    let library_draft = *library_draft;
    let overlay = *overlay;
    let model = *model;
    let locale = m.preferences.locale;
    let game = selection.read().clone();
    let is_expanded = *expanded.read();
    let enabled = interactive && !m.busy;
    let (accent, hover) = colors(game == GameId::ENDFIELD);

    // Reference All Games layout: independent full-page browsed game artwork
    // with a vertical strip of large square cover art cards (selected card larger).
    let mut strip = rect().spacing(15.).cross_align(Alignment::Center);
    for definition in GAME_DEFINITIONS.iter() {
        let id = definition.game_id();
        let active = game == id;
        let name = game_group(&id);
        let side = if active {
            CATALOG_CARD_SELECTED
        } else {
            CATALOG_CARD_IDLE
        };
        let radius = if active { 15. } else { 12. };
        let press_id = id.clone();
        strip = strip.child(
            // Place shadow outside Button because Freya's Button clips overflow.
            rect()
                .width(Size::px(side))
                .height(Size::px(side))
                .corner_radius(radius)
                .shadow((3., 3., 6., 0., (0, 0, 0, 140)))
                .child(
                    Button::new()
                        .flat()
                        .width(Size::fill())
                        .height(Size::fill())
                        .padding(0.)
                        .corner_radius(radius)
                        .enabled(enabled)
                        .background((0, 0, 0, 0))
                        .hover_background((255, 255, 255, 18))
                        .on_press(move |_| {
                            if *selection.peek() != press_id {
                                selection.set(press_id.clone());
                                expanded.set(false);
                            }
                        })
                        .child(catalog_cover_art(m, &id, name, active, locale)),
                ),
        );
    }

    let primary_cta =
        pill(Text::InstallGame.get(locale), enabled, accent, hover).on_press(move |_| {
            let next = !*expanded.peek();
            expanded.set(next);
        });
    let mut footer_column = rect()
        .position(
            Position::new_absolute()
                .bottom(FOOTER_BOTTOM)
                .right(FOOTER_RIGHT),
        )
        .layer(5)
        .spacing(8.)
        .cross_align(Alignment::End);
    if is_expanded {
        let max_list_height = (stage_height - 230.).clamp(120., 340.);
        footer_column = footer_column.child(catalog_channels_panel(
            model,
            overlay,
            &game,
            install_draft,
            library_draft,
            max_list_height,
            enabled,
        ));
    }
    footer_column = footer_column.child(
        rect()
            .corner_radius(30.)
            .shadow((0., 3., 10., 0., (0, 0, 0, 140)))
            .child(primary_cta),
    );

    catalog_stage_art(m, &game)
        // Keep the artwork treatment consistent behind the footer.
        .child(
            rect()
                .position(Position::new_absolute().bottom(0.).left(0.))
                .width(Size::fill())
                .height(Size::px(220.))
                .background(
                    LinearGradient::new()
                        .angle(0.)
                        .stop(((24, 23, 26, 0), 0.))
                        .stop(((24, 23, 26, 86), 55.))
                        .stop(((24, 23, 26, 168), 100.)),
                ),
        )
        .child(
            rect()
                .width(Size::fill())
                .height(Size::fill())
                .child(
                    rect()
                        .position(Position::new_absolute().top(0.).left(40.))
                        .height(Size::fill())
                        .main_align(Alignment::Center)
                        .child(strip),
                )
                .child(footer_column)
                .maybe_child((interactive && !m.removed_entries.is_empty()).then(|| {
                    rect()
                        .position(Position::new_absolute().top(76.).right(40.))
                        .width(Size::px(340.))
                        .child(undo_toast(m, model, overlay))
                })),
        )
}

fn catalog_channels_panel(
    mut model: State<Model>,
    mut overlay: State<Overlay>,
    game: &GameId,
    mut install_draft: State<String>,
    mut library_draft: State<String>,
    max_list_height: f32,
    enabled: bool,
) -> Rect {
    let m = model.read();
    let locale = m.preferences.locale;
    let checking_library = m.paths.iter().any(|path| !m.locals.contains_key(path));
    let identity_unknown = m
        .paths
        .iter()
        .any(|path| !matches!(m.locals.get(path), Some(Some(local)) if local.target().is_ok()));
    let mut channels = rect().width(Size::fill()).spacing(2.);
    let mut available_targets = Vec::new();
    for target in catalog::targets(game) {
        let installed = m
            .locals
            .values()
            .flatten()
            .any(|local| local.target().ok().as_ref() == Some(&target));
        if installed || identity_unknown {
            continue;
        }
        available_targets.push(target);
    }
    let row_count = available_targets.len();
    for target in available_targets {
        let channel_label = target_channel_label(&target);
        channels = channels.child(
            menu_item(channel_label, enabled && !checking_library).on_press(move |_| {
                model.write().install_error = None;
                install_draft.set(String::new());
                overlay.set(Overlay::NewInstall(target.clone()));
            }),
        );
    }
    let row_height = 38.;
    let rows_height = row_height * row_count as f32;
    let rows = if rows_height > max_list_height {
        ScrollView::new()
            .height(Size::px(max_list_height))
            .child(channels)
            .into_element()
    } else {
        channels.into_element()
    };
    glass()
        .width(Size::px(220.))
        .padding(8.)
        .spacing(2.)
        .corner_radius(14.)
        .background((24, 23, 26, 245))
        .backdrop_blur(6.)
        .maybe_child((row_count > 0).then_some(rows))
        .maybe_child((row_count > 0).then(|| {
            rect()
                .width(Size::fill())
                .height(Size::px(1.))
                .background((255, 255, 255, 22))
        }))
        .child(
            menu_item(Text::AddExisting.get(locale), enabled).on_press(move |_| {
                library_draft.set(String::new());
                model.write().registration_error = None;
                overlay.set(Overlay::AddExisting);
            }),
        )
}

fn new_install_page(
    m: &Model,
    mut model: State<Model>,
    mut overlay: State<Overlay>,
    target: &GameTarget,
    draft: State<String>,
    mut library_draft: State<String>,
    interactive: bool,
) -> Rect {
    let locale = m.preferences.locale;
    let game = target.game().clone();
    let title = game_title(locale, game_group(&game));
    let mut panel = glass()
        .width(Size::fill())
        .content(Content::Flex)
        .spacing(12.)
        .child(
            label()
                .text(format!("{} · {title}", Text::InstallGame.get(locale)))
                .font_size(24.)
                .font_weight(FontWeight::BOLD),
        )
        .child(
            label()
                .text(target_channel_label(target))
                .font_size(15.)
                .color(MUTED),
        );
    if m.busy {
        let mut lanes = rect().width(Size::fill()).spacing(8.);
        for lane in &m.lanes {
            lanes = lanes.child(progress(locale, lane, colors(game == GameId::ENDFIELD).0));
        }
        panel = panel
            .child(
                label()
                    .text(Text::InstallRunning.get(locale))
                    .font_size(15.),
            )
            .child(ScrollView::new().height(Size::px(200.)).child(lanes));
    } else if let Some(InstallFailure::Registration { path, detail }) = &m.install_error {
        let path = path.to_string_lossy().into_owned();
        panel = panel
            .child(diagnostic(locale, Text::RegistrationFailed, detail))
            .child(
                rect()
                    .horizontal()
                    .spacing(10.)
                    .child(
                        utility(Text::Back.get(locale), interactive)
                            .on_press(move |_| overlay.set(Overlay::Catalog)),
                    )
                    .child(
                        utility(Text::AddExisting.get(locale), interactive).on_press(move |_| {
                            library_draft.set(path.clone());
                            model.write().registration_error = None;
                            overlay.set(Overlay::AddExisting);
                        }),
                    ),
            );
    } else {
        let target = target.clone();
        panel = panel
            .child(
                label()
                    .text(Text::InstallDestinationHelp.get(locale))
                    .font_size(13.)
                    .color(MUTED),
            )
            .child(
                rect()
                    .width(Size::fill())
                    .horizontal()
                    .spacing(8.)
                    .content(Content::Flex)
                    .child(
                        rect().width(Size::flex(1.)).child(
                            Input::new(draft)
                                .expanded()
                                .width(Size::fill())
                                .placeholder(Text::GameFolder.get(locale)),
                        ),
                    )
                    .child(browse_folder(locale, draft, interactive)),
            )
            .maybe_child(
                m.install_error
                    .as_ref()
                    .map(|error| install_failure(locale, error)),
            )
            .maybe_child(fixture().then(|| {
                label()
                    .text(Text::FixtureInstallDisabled.get(locale))
                    .font_size(12.)
                    .color(MUTED)
            }))
            .child(
                rect()
                    .horizontal()
                    .spacing(10.)
                    .child(
                        utility(Text::Back.get(locale), interactive)
                            .on_press(move |_| overlay.set(Overlay::Catalog)),
                    )
                    .child(
                        utility(
                            Text::DownloadAndInstall.get(locale),
                            interactive && !draft.read().trim().is_empty() && !fixture(),
                        )
                        .on_press(move |_| {
                            install_new(
                                model,
                                target.clone(),
                                PathBuf::from(draft.peek().trim()),
                                move || {
                                    overlay.set(Overlay::None);
                                },
                            )
                        }),
                    ),
            );
    }
    catalog_stage_art(m, &game)
        .center()
        .child(rect().width(Size::percent(82.)).child(panel))
}

fn install_failure(locale: MediaLocale, failure: &InstallFailure) -> Element {
    match failure {
        InstallFailure::Destination(summary, Some(detail)) => {
            diagnostic(locale, *summary, detail).into_element()
        }
        InstallFailure::Operation(detail) => {
            diagnostic(locale, Text::InstallFailed, detail).into_element()
        }
        InstallFailure::Registration { detail, .. } => {
            diagnostic(locale, Text::RegistrationFailed, detail).into_element()
        }
        InstallFailure::Destination(summary, None) => label()
            .text(summary.get(locale))
            .font_size(13.)
            .color((255, 175, 165))
            .into_element(),
        InstallFailure::WorkerStopped => label()
            .text(Text::InstallWorkerStopped.get(locale))
            .font_size(13.)
            .color((255, 175, 165))
            .into_element(),
    }
}

fn language_name(locale: MediaLocale) -> &'static str {
    match locale {
        MediaLocale::English => "English",
        MediaLocale::SimplifiedChinese => "简体中文",
        MediaLocale::TraditionalChinese => "繁體中文",
    }
}

// Exact logical metrics disassembled from GRYPHLINK 1.7.4 Games.exe
// (CSettingDlg, CCommonSetting, CLauncherInfo).
const SETTINGS_DLG_W: f32 = 769.;
const SETTINGS_DLG_H: f32 = 432.;
const SETTINGS_LEFT_W: f32 = 184.;
const SETTINGS_PANEL_RADIUS: f32 = 16.;
const SETTINGS_CARD_RADIUS: f32 = 8.;
const SETTINGS_LEFT_HEADER_H: f32 = 44.;
const SETTINGS_RIGHT_HEADER_H: f32 = 40.;
const SETTINGS_TAB_H: f32 = 40.;
const SETTINGS_GROUP_HEADER_H: f32 = 50.;
const SETTINGS_ROW_H: f32 = 40.;
const SETTINGS_SCROLL_PAD_L: f32 = 16.;
const SETTINGS_SCROLL_PAD_R: f32 = 6.;
const SETTINGS_BODY_PAD_R: f32 = 6.;
const SETTINGS_PANEL_BG: Rgb = (24, 23, 26); // #18171A
const SETTINGS_BORDER_A: u8 = 26; // rgba(255,255,255,26)
const SETTINGS_CARD_BG_A: u8 = 13; // rgb(255,255,255,13)
const SETTINGS_COMBO_HOVER_BG: Rgb = (50, 49, 51); // rgb(50,49,51)

/// `CCommonSetting` `widget_11` + `comboBoxLanguage`: borderless, transparent
/// at rest (`background-color: transparent; border: none;`), `rgb(50,49,51)` on
/// hover/open. The dropdown list is rendered separately as a floating overlay
/// inside `right_panel` so opening it does not reflow neighboring cards.
fn language_setting(locale: MediaLocale, mut lang_open: State<bool>) -> Rect {
    let expanded = *lang_open.read();
    rect()
        .width(Size::fill())
        .height(Size::px(56.))
        .padding((8., 8., 8., 8.))
        .child(
            Button::new()
                .flat()
                .width(Size::fill())
                .height(Size::px(SETTINGS_ROW_H))
                .padding((0., 12., 0., 8.))
                .corner_radius(SETTINGS_CARD_RADIUS)
                .background(if expanded {
                    (
                        SETTINGS_COMBO_HOVER_BG.0,
                        SETTINGS_COMBO_HOVER_BG.1,
                        SETTINGS_COMBO_HOVER_BG.2,
                        255,
                    )
                } else {
                    (255, 255, 255, 0)
                })
                .hover_background(SETTINGS_COMBO_HOVER_BG)
                .color(Color::from((255u8, 255u8, 255u8, 191u8)))
                .on_press(move |_| {
                    let next = !*lang_open.peek();
                    lang_open.set(next);
                })
                .child(
                    rect()
                        .width(Size::fill())
                        .height(Size::fill())
                        .horizontal()
                        .content(Content::Flex)
                        .cross_align(Alignment::Center)
                        .child(
                            label()
                                .width(Size::flex(1.))
                                .text(language_name(locale))
                                .font_size(13.)
                                .color(Color::from((255u8, 255u8, 255u8, 191u8))),
                        )
                        .child(
                            rect()
                                .width(Size::px(16.))
                                .height(Size::px(16.))
                                .center()
                                .rotate(if expanded { 180. } else { 0. })
                                .child(
                                    SvgViewer::new(CHEVRON_ICON)
                                        .width(Size::px(14.))
                                        .height(Size::px(14.))
                                        .show_loader(false),
                                ),
                        ),
                ),
        )
}

/// Floating `QComboBox QAbstractItemView` popup rendered outside `settings_group`
/// and `ScrollView` so it never pushes `widgetStartupContainer` downward.
/// Colors match the owner's `04-reference-popover.png` (`#18171A` base,
/// restrained `rgba(255,255,255,20)` border, `#464548` / `alpha 50` selected row).
fn language_dropdown_popup(
    locale: MediaLocale,
    mut model: State<Model>,
    mut lang_open: State<bool>,
    popup_width: f32,
) -> Rect {
    let mut options = rect()
        .position(
            Position::new_absolute()
                .top(
                    SETTINGS_RIGHT_HEADER_H
                        + SETTINGS_GROUP_HEADER_H
                        + 1.
                        + 8.
                        + SETTINGS_ROW_H
                        + 4.,
                )
                .left(SETTINGS_SCROLL_PAD_L + 8.),
        )
        .width(Size::px(popup_width.max(160.)))
        .layer(Layer::OverlayLevel(2))
        .padding(6.)
        .spacing(2.)
        .corner_radius(SETTINGS_CARD_RADIUS)
        .background(SETTINGS_PANEL_BG)
        .border(
            Border::new()
                .width(1.)
                .fill((255, 255, 255, 20))
                .alignment(BorderAlignment::Inner),
        )
        .shadow((0., 2., 10., 0., (0, 0, 0, 140)));
    for choice in MediaLocale::ALL {
        let selected = choice == locale;
        options = options.child(
            Button::new()
                .flat()
                .width(Size::fill())
                .height(Size::px(36.))
                .padding((0., 8., 0., 8.))
                .corner_radius(6.)
                .background(if selected {
                    (255, 255, 255, 50)
                } else {
                    (255, 255, 255, 0)
                })
                .hover_background(if selected {
                    (255, 255, 255, 56)
                } else {
                    (255, 255, 255, 26)
                })
                .color(WHITE)
                .on_press(move |_| {
                    let mut m = model.write();
                    if m.preferences.locale != choice {
                        m.preferences.locale = choice;
                        m.catalog_artwork.clear();
                        m.home_media.clear();
                        m.previous_home_media = None;
                        m.feed_key = None;
                        m.feed = Default::default();
                        m.remember_preferences();
                    }
                    lang_open.set(false);
                })
                .child(
                    rect()
                        .width(Size::fill())
                        .height(Size::fill())
                        .horizontal()
                        .content(Content::Flex)
                        .cross_align(Alignment::Center)
                        .child(
                            label()
                                .width(Size::flex(1.))
                                .text(language_name(choice))
                                .font_size(14.)
                                .color(WHITE),
                        )
                        .maybe_child(selected.then(TickIcon::new)),
                ),
        );
    }
    options
}

#[derive(Clone, PartialEq)]
struct SettingsDialog {
    model: State<Model>,
    overlay: State<Overlay>,
    page: SettingsPage,
    window_size: Size2D,
    shell_origin: (f32, f32),
}

impl Component for SettingsDialog {
    fn render(&self) -> impl IntoElement {
        const MARGIN: f64 = 12.;
        let resume_checkbox_id = use_a11y();
        let resume_checkbox_focus = use_focus(resume_checkbox_id);
        let mut lang_open = use_state(|| false);
        let mut position = use_state(|| None::<CursorPoint>);
        let mut drag_offset = use_state(|| None::<CursorPoint>);
        let window_focused = *Platform::get().current_window().is_app_focused.read();
        use_side_effect_with_deps(&window_focused, move |focused| {
            if !focused {
                drag_offset.set_if_modified(None);
            }
        });

        let w = self.window_size.width;
        let h = self.window_size.height;
        let (ox, oy) = (
            f64::from(self.shell_origin.0),
            f64::from(self.shell_origin.1),
        );
        // CSettingDlg exact logical size: 769x432 (184 left + 585 right).
        // Clamped only if the viewport is smaller than the dialog plus margins.
        let width = SETTINGS_DLG_W.min((w - (MARGIN as f32) * 2.).max(640.));
        let height = SETTINGS_DLG_H.min((h - (MARGIN as f32) * 2.).max(360.));
        let clamp_origin = move |point: CursorPoint| {
            let min_x = ox + MARGIN;
            let min_y = oy + MARGIN;
            CursorPoint::new(
                point
                    .x
                    .clamp(min_x, (ox + f64::from(w - width) - MARGIN).max(min_x)),
                point
                    .y
                    .clamp(min_y, (oy + f64::from(h - height) - MARGIN).max(min_y)),
            )
        };
        let origin = clamp_origin(position.read().unwrap_or_else(|| {
            CursorPoint::new(
                ox + f64::from(w - width) / 2.,
                oy + f64::from(h - height) / 2.,
            )
        }));

        let m = self.model.read();
        let locale = m.preferences.locale;
        let overlay = self.overlay;
        let title = Text::Settings.get(locale);
        let start_drag = move |e: Event<PointerEventData>| {
            if e.is_primary() {
                let cursor = e.global_location();
                drag_offset.set(Some(CursorPoint::new(
                    cursor.x - origin.x,
                    cursor.y - origin.y,
                )));
            }
        };

        let border_color = (255u8, 255u8, 255u8, SETTINGS_BORDER_A);

        // #leftPanelBK + #leftPanelContainer: #18171A fill, 16px left radii,
        // 1px border on left/top/bottom only (no right border).
        let mut left_panel = rect()
            .width(Size::px(SETTINGS_LEFT_W))
            .height(Size::fill())
            .corner_radius(CornerRadius::new(
                SETTINGS_PANEL_RADIUS,
                0.,
                0.,
                SETTINGS_PANEL_RADIUS,
            ))
            .overflow(Overflow::Clip)
            .background(SETTINGS_PANEL_BG)
            .border(
                Border::new()
                    .width(BorderWidth {
                        top: 1.,
                        right: 0.,
                        bottom: 1.,
                        left: 1.,
                    })
                    .fill(border_color)
                    .alignment(BorderAlignment::Inner),
            )
            .child(
                rect()
                    .width(Size::fill())
                    .height(Size::px(SETTINGS_LEFT_HEADER_H))
                    .horizontal()
                    .cross_align(Alignment::Center)
                    .padding((0., 8., 0., 12.))
                    .spacing(4.)
                    .cursor(CursorIcon::Move)
                    .on_pointer_down(start_drag)
                    .child(
                        rect()
                            .width(Size::px(24.))
                            .height(Size::px(24.))
                            .center()
                            .child(
                                SvgViewer::new(SETTINGS_ICON)
                                    .width(Size::px(18.))
                                    .height(Size::px(18.))
                                    .show_loader(false),
                            ),
                    )
                    .child(
                        label()
                            .text(title)
                            .font_size(16.)
                            .font_weight(FontWeight::MEDIUM)
                            .color(WHITE),
                    ),
            );
        // widgetTabContainer (left 10, right 8) + widgetBtnContainer (top 1, spacing 4)
        let mut nav = rect()
            .width(Size::fill())
            .padding((1., 8., 0., 10.))
            .spacing(4.);
        for (page, name) in [
            (SettingsPage::Launcher, Text::LauncherSettings),
            (SettingsPage::About, Text::About),
        ] {
            let selected = self.page == page;
            nav = nav.child(
                Button::new()
                    .flat()
                    .width(Size::fill())
                    .height(Size::px(SETTINGS_TAB_H))
                    .padding((0., 8., 1., 16.))
                    .corner_radius(SETTINGS_CARD_RADIUS)
                    .background(if selected {
                        (255, 255, 255, 48)
                    } else {
                        (255, 255, 255, 0)
                    })
                    .hover_background(if selected {
                        (255, 255, 255, 56)
                    } else {
                        (255, 255, 255, 26)
                    })
                    .color(if selected {
                        Color::from(WHITE)
                    } else {
                        Color::from((255u8, 255u8, 255u8, 90u8))
                    })
                    .on_press(move |_| {
                        lang_open.set(false);
                        open_settings(overlay, page);
                    })
                    .child(
                        rect()
                            .width(Size::fill())
                            .height(Size::fill())
                            .horizontal()
                            .cross_align(Alignment::Center)
                            .child(label().text(name.get(locale)).font_size(14.).font_weight(
                                if selected {
                                    FontWeight::MEDIUM
                                } else {
                                    FontWeight::NORMAL
                                },
                            )),
                    ),
            );
        }
        left_panel = left_panel.child(nav);

        // widget_2 right header: height 40, margins (L=0, T=10, R=10, B=6).
        let right_header = rect()
            .width(Size::fill())
            .height(Size::px(SETTINGS_RIGHT_HEADER_H))
            .horizontal()
            .content(Content::Flex)
            .cross_align(Alignment::Center)
            .padding((10., 10., 6., 0.))
            .child(
                rect()
                    .width(Size::flex(1.))
                    .height(Size::fill())
                    .cursor(CursorIcon::Move)
                    .on_pointer_down(start_drag),
            )
            .child(
                Button::new()
                    .flat()
                    .width(Size::px(24.))
                    .height(Size::px(24.))
                    .corner_radius(6.)
                    .hover_background((255, 255, 255, 26))
                    .child(icon(CLOSE_ICON, Text::Close.get(locale)))
                    .on_press(move |_| dismiss_overlay(overlay)),
            );

        // widget_9 verticalLayout_2: spacing 12, right margin 6 before 4px scrollbar.
        let mut body = rect()
            .width(Size::fill())
            .padding((0., SETTINGS_BODY_PAD_R, 12., 0.))
            .spacing(12.);
        let model = self.model;
        let version_text = format!("V{}", env!("CARGO_PKG_VERSION"));
        body = match self.page {
            SettingsPage::Launcher => body
                .child(settings_group(
                    Text::LauncherLanguage.get(locale),
                    None,
                    language_setting(locale, lang_open),
                ))
                .child(settings_group(
                    Text::StartupSettings.get(locale),
                    None,
                    resume_last_game_setting(
                        locale,
                        m.preferences.resume_last_game,
                        model,
                        resume_checkbox_id,
                        resume_checkbox_focus() == Focus::Keyboard,
                    ),
                )),
            SettingsPage::About => body.child(settings_group(
                Text::LauncherVersion.get(locale),
                Some(version_text),
                rect()
                    .width(Size::fill())
                    .padding((12., 16., 16., 16.))
                    .child(
                        label()
                            .text(Text::AboutHelp.get(locale))
                            .font_size(12.)
                            .color(Color::from((255u8, 255u8, 255u8, 90u8))),
                    ),
            )),
        };
        if let Some(error) = &m.preference_error {
            body = body.child(diagnostic(locale, Text::SettingsFailed, error));
        }

        // Exact QScrollBar:vertical (width 4px, radius 2px, transparent track,
        // handle rgba(255,255,255,64)).
        let scrollbar_theme = ScrollBarThemePartial {
            background: Some(Preference::Specific(Color::TRANSPARENT)),
            thumb_background: Some(Preference::Specific(Color::from((
                255u8, 255u8, 255u8, 64u8,
            )))),
            hover_thumb_background: Some(Preference::Specific(Color::from((
                255u8, 255u8, 255u8, 64u8,
            )))),
            active_thumb_background: Some(Preference::Specific(Color::from((
                255u8, 255u8, 255u8, 96u8,
            )))),
            thumb_cross_size: Some(Preference::Specific(4.)),
            expanded_thumb_cross_size: Some(Preference::Specific(4.)),
            opacity: Some(Preference::Specific(255.)),
            expanded_opacity: Some(Preference::Specific(255.)),
            cross_gap: Some(Preference::Specific(0.)),
            expanded_cross_gap: Some(Preference::Specific(0.)),
        };

        let dropdown_open = self.page == SettingsPage::Launcher && *lang_open.read();

        // #rightPanelBK + #rightPanelContainer: #18171A fill, 16px right radii,
        // 1px border on all 4 sides (left border acts as the single center divider).
        let mut right_panel = rect()
            .width(Size::flex(1.))
            .height(Size::fill())
            .corner_radius(CornerRadius::new(
                0.,
                SETTINGS_PANEL_RADIUS,
                SETTINGS_PANEL_RADIUS,
                0.,
            ))
            .overflow(Overflow::Clip)
            .background(SETTINGS_PANEL_BG)
            .border(
                Border::new()
                    .width(1.)
                    .fill(border_color)
                    .alignment(BorderAlignment::Inner),
            )
            .content(Content::Flex)
            .child(right_header)
            .child(
                rect()
                    .width(Size::fill())
                    .height(Size::flex(1.))
                    .padding((0., SETTINGS_SCROLL_PAD_R, 0., SETTINGS_SCROLL_PAD_L))
                    .child(
                        ScrollView::new()
                            .key(self.page)
                            .height(Size::fill())
                            .scrollbar(move |ctx| {
                                ScrollBar::new(ctx).theme(scrollbar_theme.clone()).into()
                            })
                            .child(body),
                    ),
            );
        if dropdown_open {
            let popup_width = width
                - SETTINGS_LEFT_W
                - SETTINGS_SCROLL_PAD_L
                - SETTINGS_SCROLL_PAD_R
                - SETTINGS_BODY_PAD_R
                - 16.;
            right_panel = right_panel
                .child(
                    rect()
                        .position(Position::new_absolute().top(0.).left(0.))
                        .width(Size::fill())
                        .height(Size::fill())
                        .layer(Layer::OverlayLevel(1))
                        .on_pointer_down(move |_| {
                            lang_open.set(false);
                        }),
                )
                .child(language_dropdown_popup(
                    locale,
                    model,
                    lang_open,
                    popup_width,
                ));
        }

        // Transparent CSettingDlg shell holding the two touching rounded panels.
        // No outer modal_frame border so panel borders are drawn exactly once.
        rect()
            .position(
                Position::new_global()
                    .left(origin.x as f32)
                    .top(origin.y as f32),
            )
            .layer(41)
            .width(Size::px(width))
            .height(Size::px(height))
            .corner_radius(SETTINGS_PANEL_RADIUS)
            .shadow((0., 2., 8., 0., (0, 0, 0, 166)))
            .color(WHITE)
            .a11y_role(AccessibilityRole::Dialog)
            .a11y_alt(title)
            .horizontal()
            .content(Content::Flex)
            .on_global_pointer_move(move |e: Event<PointerEventData>| {
                if let Some(offset) = *drag_offset.peek() {
                    let cursor = e.global_location();
                    position.set_if_modified(Some(clamp_origin(CursorPoint::new(
                        cursor.x - offset.x,
                        cursor.y - offset.y,
                    ))));
                }
            })
            .on_global_pointer_up(move |e: Event<PointerEventData>| {
                if e.is_primary() {
                    drag_offset.set_if_modified(None);
                }
            })
            .child(left_panel)
            .child(right_panel)
    }
}

/// Borderless card container matching `CCommonSetting` / `CLauncherInfo`:
/// `background-color: rgb(255,255,255,13); border: none; border-radius: 8px;`.
/// Header is 50px tall (`L=16, R=12`) followed by a full-width 1px
/// `rgba(255,255,255,26)` rule; rows own their own per-section margins.
fn settings_group(
    title: &'static str,
    header_right: Option<String>,
    rows: impl IntoElement,
) -> Rect {
    let mut header = rect()
        .width(Size::fill())
        .height(Size::px(SETTINGS_GROUP_HEADER_H))
        .horizontal()
        .content(Content::Flex)
        .cross_align(Alignment::Center)
        .padding((16., 12., 16., 16.))
        .child(
            label()
                .width(Size::flex(1.))
                .text(title)
                .font_size(14.)
                .font_weight(FontWeight::MEDIUM)
                .color(WHITE),
        );
    if let Some(value) = header_right {
        header = header.child(
            label()
                .text(value)
                .font_size(13.)
                .color(Color::from((255u8, 255u8, 255u8, 140u8))),
        );
    }
    rect()
        .width(Size::fill())
        .corner_radius(SETTINGS_CARD_RADIUS)
        .overflow(Overflow::Clip)
        .background((255, 255, 255, SETTINGS_CARD_BG_A))
        .a11y_role(AccessibilityRole::Group)
        .a11y_alt(title)
        .child(header)
        .child(rect().width(Size::fill()).height(Size::px(1.)).background((
            255,
            255,
            255,
            SETTINGS_BORDER_A,
        )))
        .child(rect().width(Size::fill()).child(rows))
}

/// `widgetStartupContainer` content aligned to `05-reference-checkbox.png`:
/// compact 14/16 vertical padding, 16x16 indicator (white with `#020202` check
/// when checked, `#5B5A5C` when unchecked), tight 3px gap to help text indented
/// flush with the label (`L=24` = 16px box + 8px spacing).
fn resume_last_game_setting(
    locale: MediaLocale,
    checked: bool,
    mut model: State<Model>,
    id: AccessibilityId,
    focused: bool,
) -> Rect {
    let title = Text::ResumeLastGame.get(locale);
    let description = Text::ResumeLastGameHelp.get(locale);
    rect()
        .a11y_id(id)
        .a11y_focusable(Focusable::Enabled)
        .a11y_role(AccessibilityRole::CheckBox)
        .a11y_alt(title)
        .a11y_builder(move |node| {
            node.set_toggled(checked.into());
            node.set_description(description);
        })
        .width(Size::fill())
        .padding((14., 16., 16., 16.))
        .maybe(focused, |el| {
            el.border(
                Border::new()
                    .fill((255, 255, 255, 185))
                    .width(1.)
                    .alignment(BorderAlignment::Inner),
            )
        })
        .cursor(CursorIcon::Pointer)
        .on_focus_press(move |_| id.request_focus())
        .on_press(move |_| {
            let mut m = model.write();
            m.preferences.resume_last_game = !m.preferences.resume_last_game;
            m.remember_preferences();
        })
        .child(
            rect()
                .width(Size::fill())
                .horizontal()
                .content(Content::Flex)
                .cross_align(Alignment::Center)
                .spacing(8.)
                .child(
                    rect()
                        .width(Size::px(16.))
                        .height(Size::px(16.))
                        .corner_radius(3.)
                        .background(if checked {
                            (255, 255, 255)
                        } else {
                            (91, 90, 92)
                        })
                        .center()
                        .maybe_child(checked.then(|| {
                            SvgViewer::new(
                                r#"<svg viewBox="0 0 333 263" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M304.109 0L333 28.8909L99.1812 262.71L70.2903 233.819L304.109 0Z"/><path d="M0 163.53L27.1003 136.429L126.003 235.332L98.9029 262.433L0 163.53Z"/></svg>"#
                                    .as_bytes(),
                            )
                            .width(Size::px(10.))
                            .height(Size::px(10.))
                            .fill((2, 2, 2))
                            .show_loader(false)
                        })),
                )
                .child(
                    label()
                        .width(Size::flex(1.))
                        .text(title)
                        .font_size(13.)
                        .color(if checked {
                            Color::from(WHITE)
                        } else {
                            Color::from((255u8, 255u8, 255u8, 191u8))
                        }),
                ),
        )
        .child(
            rect()
                .width(Size::fill())
                .padding((3., 0., 0., 24.))
                .child(
                    label()
                        .text(description)
                        .font_size(12.)
                        .color(Color::from((255u8, 255u8, 255u8, 90u8))),
                ),
        )
}

fn undo_toast(m: &Model, mut model: State<Model>, overlay: State<Overlay>) -> impl IntoElement {
    let locale = m.preferences.locale;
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
                    .text(Text::UndoSummary.with(locale, m.removed_entries.len()))
                    .font_size(12.)
                    .color(WHITE),
            ),
        )
        .child(utility(Text::Undo.get(locale), !m.busy).on_press(move |_| {
            let target = model.write().undo_forget();
            if let Some(path) = target {
                choose_install(overlay, model, path);
            }
        }))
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
fn diagnostic(locale: MediaLocale, title: Text, error: &str) -> impl IntoElement {
    freya::prelude::Accordion::new()
        .header(
            label()
                .text(title.get(locale))
                .font_size(12.)
                .color((255, 175, 165)),
        )
        .child(
            label()
                .text(error.to_owned())
                .font_size(12.)
                .max_lines(5)
                .color(MUTED),
        )
}

fn progress(locale: MediaLocale, lane: &LaneView, accent: Rgb) -> impl IntoElement {
    let scope = match lane.lane.scope {
        ProgressScope::Integrity => Text::Integrity.get(locale),
        ProgressScope::FileEnsure => Text::GameFiles.get(locale),
        ProgressScope::Vfs => Text::Resources.get(locale),
        ProgressScope::Archive => Text::Archive.get(locale),
        ProgressScope::Predownload => Text::Predownload.get(locale),
    };
    let title = match (lane.lane.scope, lane.lane.phase) {
        (_, ProgressPhase::Verify) => Text::VerifyFiles.get(locale),
        (_, ProgressPhase::Download) => Text::Downloading.get(locale),
        (_, ProgressPhase::Extract) => Text::Extracting.get(locale),
        (_, ProgressPhase::Commit) => Text::Committing.get(locale),
        (_, ProgressPhase::Patch) => Text::Patching.get(locale),
        _ => Text::Cleaning.get(locale),
    };
    let mut row = rect().width(Size::fill()).spacing(4.).child(
        rect()
            .horizontal()
            .width(Size::fill())
            .content(Content::Flex)
            .child(label().text(format!("{scope} · {title}")).font_size(12.))
            .child(rect().width(Size::flex(1.)))
            .child(label().text(lane.label(locale)).font_size(12.).color(MUTED)),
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
        row = row.child(diagnostic(locale, Text::OperationFailed, reason));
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
        let e = PathBuf::from("endfield/official");
        let m = Model {
            paths: vec![a.clone(), b.clone(), y.clone(), e.clone()],
            labels: [
                (a.clone(), "Arknights · CN · Bilibili".into()),
                (b.clone(), "Arknights · Hypergryph".into()),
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
                .map(|item| channel_caption(&item.channel))
                .collect::<Vec<_>>(),
            vec!["Bilibili", "Hypergryph", "Yostar · JP", "Gryphline"]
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
        assert_eq!(channel_caption("CN · 99/99"), "99/99");
    }
    #[test]
    fn channel_captions_strip_legacy_cli_aliases() {
        for (raw, expected) in [
            ("CN · Bilibili", "Bilibili"),
            ("CN · Official", "Hypergryph"),
            ("Global · Official", "Gryphline"),
            ("Global · Epic", "Gryphline · Epic Games"),
            ("Global · Google Play", "Gryphline · Google Play"),
            ("EN · YoStar", "Yostar · EN"),
            ("JP · YoStar", "Yostar · JP"),
            ("KR · YoStar", "Yostar · KR"),
            ("CN · 99/99", "99/99"),
        ] {
            let caption = channel_caption(raw);
            assert_eq!(caption, expected);
            for forbidden in ["CN", "Global", "China", "中國", "中国", "全球"] {
                assert!(
                    !caption.contains(forbidden),
                    "caption {caption:?} leaked forbidden alias {forbidden:?}"
                );
            }
        }
    }
    #[test]
    fn local_status_and_confirmation_do_not_overlap_at_minimum_width() {
        let width = 820.;
        let stage = width - 2. * ROOT_PAD - ROOT_GAP - RAIL_WIDTH;
        assert!(FOOTER_LEFT + news_width(width) + 16. <= stage - FOOTER_RIGHT - CONFIRMATION_WIDTH);
        const { assert!(ACTION_ROW_WIDTH <= CONFIRMATION_WIDTH) };
        // Primary action hitbox and embedded circular menu trigger stay disjoint inside the outer pill.
        let primary_right = ACTION_ROW_WIDTH - CTA_HEIGHT;
        let menu_left = primary_right + MENU_INSET;
        assert!(primary_right < menu_left);
        assert_eq!(MENU_EMBEDDED_DIAMETER + 2. * MENU_INSET, CTA_HEIGHT);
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
