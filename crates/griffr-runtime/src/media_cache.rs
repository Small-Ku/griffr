//! Verified public launcher artwork and localized announcements.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Datelike, Utc};
use futures_util::StreamExt;
use griffr_core::{GameId, GameTarget, RegionId};
use griffr_hypergryph_api::client::ApiClient;
use md5::{Digest, Md5};
use sha2::Sha256;

const MEDIA_LIMIT: usize = 16 * 1024 * 1024;
const ICON_LIMIT: usize = 256 * 1024;
const PUBLIC_MEDIA_ORIGINS: [&str; 3] = [
    "https://hg-utils-public.hycdn.cn/",
    "https://gl-utils-public.hg-cdn.com/",
    griffr_yostar_api::YOSTAR_PUBLIC_MEDIA_ORIGIN,
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsItem {
    pub id: String,
    pub text: String,
    pub date_label: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewsSection {
    pub tab_name: String,
    pub items: Vec<NewsItem>,
}

pub fn strip_html_tags(input: &str) -> String {
    const BLOCK_TAGS: &[&str] = &[
        "address",
        "article",
        "aside",
        "blockquote",
        "br",
        "div",
        "footer",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hr",
        "li",
        "main",
        "nav",
        "ol",
        "p",
        "pre",
        "section",
        "table",
        "tr",
        "ul",
    ];
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '<' {
            out.push(ch);
            continue;
        }
        let mut tag = String::new();
        for tag_ch in chars.by_ref() {
            if tag_ch == '>' {
                break;
            }
            tag.push(tag_ch);
        }
        let name = tag
            .trim_start()
            .trim_start_matches('/')
            .split(|ch: char| ch.is_ascii_whitespace() || ch == '/' || ch == '>')
            .next()
            .unwrap_or_default()
            .to_ascii_lowercase();
        if BLOCK_TAGS.contains(&name.as_str()) && !out.ends_with(char::is_whitespace) {
            out.push(' ');
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn format_unix_ms(ts_ms: &str) -> Option<String> {
    let millis = ts_ms.parse::<i64>().ok()?;
    format_unix_ms_i64(millis)
}

fn format_unix_ms_i64(millis: i64) -> Option<String> {
    let dt = DateTime::<Utc>::from_timestamp_millis(millis)?;
    if dt.year() == Utc::now().year() {
        Some(dt.format("%m/%d").to_string())
    } else {
        Some(dt.format("%Y/%m/%d").to_string())
    }
}

pub fn safe_external_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    parsed.host_str()?;
    Some(parsed.to_string())
}

/// UI locales with verified launcher-media coverage. Provider support is
/// resolved independently of the language used for launcher chrome.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum MediaLocale {
    English,
    SimplifiedChinese,
    #[default]
    TraditionalChinese,
}

impl MediaLocale {
    pub const ALL: [Self; 3] = [
        Self::English,
        Self::SimplifiedChinese,
        Self::TraditionalChinese,
    ];

    fn for_region(self, region: RegionId) -> Option<&'static str> {
        match (region, self) {
            (RegionId::Sg, Self::English) => Some("en-us"),
            (RegionId::Cn | RegionId::Sg, Self::SimplifiedChinese) => Some("zh-cn"),
            (RegionId::Sg, Self::TraditionalChinese) => Some("zh-tw"),
            _ => None,
        }
    }
    // China still provides channel artwork when the UI language has no feed.
    pub fn media_request_language(self, region: RegionId) -> Option<&'static str> {
        self.for_region(region)
            .or_else(|| (region == RegionId::Cn).then_some("zh-cn"))
    }
}

#[derive(Debug, Clone, Default)]
pub struct LauncherMedia {
    pub background: Option<PathBuf>,
    pub banners: Vec<NewsBanner>,
    pub news: Vec<NewsSection>,
}

/// Separate catalog artwork returned by `get_game_image` for All Games.
/// Kept distinct from [`LauncherMedia::background`] (`get_main_bg_image`).
#[derive(Debug, Clone, Default)]
pub struct CatalogArtwork {
    pub background: Option<PathBuf>,
    pub cover: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct NewsBanner {
    pub image: PathBuf,
    pub url: Option<String>,
}

pub async fn fetch_catalog_artwork(
    target: &GameTarget,
    locale: MediaLocale,
    cache: &Path,
) -> Result<CatalogArtwork> {
    let GameTarget::Hypergryph {
        game,
        region,
        channels,
    } = target
    else {
        return Ok(CatalogArtwork::default());
    };
    let Some(request_language) = locale.media_request_language(*region) else {
        return Ok(CatalogArtwork::default());
    };
    let target =
        griffr_hypergryph_api::resolve_api_target(game, *region, channels, &Default::default())?;
    let Some(image) = ApiClient::new()?
        .get_game_image(&target, request_language)
        .await?
    else {
        return Ok(CatalogArtwork::default());
    };
    let (background, cover) = futures_util::join!(
        async {
            if image.bg.trim().is_empty() {
                None
            } else {
                cache_catalog_image(&image.bg, cache, false).await.ok()
            }
        },
        async {
            if image.cover.trim().is_empty() {
                None
            } else {
                cache_catalog_image(&image.cover, cache, false).await.ok()
            }
        },
    );
    Ok(CatalogArtwork { background, cover })
}

/// Replay `get_game_image` catalog artwork strictly from `asset_dir` without
/// falling back to home `get_main_bg_image` or news banner images.
pub fn catalog_artwork_from_batch_bytes(
    target: &GameTarget,
    batch_bytes: &[u8],
    asset_dir: &Path,
) -> Result<CatalogArtwork> {
    let GameTarget::Hypergryph { .. } = target else {
        return Ok(CatalogArtwork::default());
    };
    let response: griffr_hypergryph_api::BatchResponse = serde_json::from_slice(batch_bytes)?;
    let image = response
        .responses
        .into_iter()
        .find_map(|proxy_response| match proxy_response {
            griffr_hypergryph_api::ProxyResponse::GetGameImage { rsp } => rsp,
            _ => None,
        });
    let Some(image) = image else {
        return Ok(CatalogArtwork::default());
    };
    Ok(CatalogArtwork {
        background: read_catalog_image(asset_dir, &image.bg),
        cover: read_catalog_image(asset_dir, &image.cover),
    })
}

pub async fn fetch_launcher_media(
    target: &GameTarget,
    locale: MediaLocale,
    cache: &Path,
) -> Result<LauncherMedia> {
    match target {
        GameTarget::Hypergryph {
            game,
            region,
            channels,
        } => {
            let Some(request_language) = locale.media_request_language(*region) else {
                return Ok(LauncherMedia::default());
            };
            let target = griffr_hypergryph_api::resolve_api_target(
                game,
                *region,
                channels,
                &Default::default(),
            )?;
            let media = ApiClient::new()?
                .get_media(&target, request_language)
                .await?;
            let news = if locale.for_region(*region).is_some() {
                news_sections(media.announcements)
            } else {
                Vec::new()
            };
            let (background, banners) = futures_util::join!(
                async {
                    let bg = media.background?.main_bg_image;
                    cache_media_image(&bg.url, &bg.md5, cache).await.ok()
                },
                async {
                    if news.is_empty() {
                        return Vec::new();
                    }
                    let Some(response) = media.banners else {
                        return Vec::new();
                    };
                    let results = futures_util::future::join_all(response.banners.into_iter().map(
                        |banner| async move {
                            let image = cache_media_image(&banner.url, &banner.md5, cache)
                                .await
                                .ok()?;
                            Some(NewsBanner {
                                image,
                                url: (!banner.need_token)
                                    .then(|| safe_external_url(&banner.jump_url))
                                    .flatten(),
                            })
                        },
                    ))
                    .await;
                    results.into_iter().flatten().collect()
                },
            );
            Ok(LauncherMedia {
                background,
                banners,
                news,
            })
        }
        GameTarget::Yostar { game, region } if game.as_str() == "arknights" => {
            let media = griffr_yostar_api::fetch_yostar_public_media(*region).await?;
            Ok(launcher_media_from_yostar_public_media(media, cache).await)
        }
        GameTarget::Yostar { .. } => Ok(LauncherMedia::default()),
    }
}

fn yostar_banner_candidates(
    tabs: &[griffr_yostar_api::YostarPublicNewsTab],
) -> Vec<(String, Option<String>)> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for tab in tabs {
        for row in &tab.rows {
            let img = row.big_image.trim();
            if img.is_empty() || !seen.insert(img.to_owned()) {
                continue;
            }
            out.push((img.to_owned(), safe_external_url(&row.link)));
        }
    }
    out
}

async fn launcher_media_from_yostar_public_media(
    media: griffr_yostar_api::YostarPublicMedia,
    cache: &Path,
) -> LauncherMedia {
    let candidates = yostar_banner_candidates(&media.tabs);
    let news = yostar_news_sections(media.tabs);
    let (background, banners) = futures_util::join!(
        async {
            let url = media.background_url?;
            cache_catalog_image(&url, cache, false).await.ok()
        },
        async {
            if news.is_empty() {
                return Vec::new();
            }
            let results = futures_util::future::join_all(candidates.into_iter().map(
                |(img_url, link_url)| async move {
                    let image = cache_catalog_image(&img_url, cache, false).await.ok()?;
                    Some(NewsBanner {
                        image,
                        url: link_url,
                    })
                },
            ))
            .await;
            results.into_iter().flatten().collect()
        },
    );
    LauncherMedia {
        background,
        banners,
        news,
    }
}

/// Replay official YoStar public website media captured in the canonical
/// [`griffr_yostar_api::YostarPublicMedia`] schema strictly from `asset_dir`.
/// Empty regions (such as KR) return empty media without cross-region fallback.
pub fn launcher_media_from_yostar_bytes(bytes: &[u8], asset_dir: &Path) -> Result<LauncherMedia> {
    let media: griffr_yostar_api::YostarPublicMedia = serde_json::from_slice(bytes)?;
    let candidates = yostar_banner_candidates(&media.tabs);
    let background = media
        .background_url
        .as_deref()
        .and_then(|url| read_catalog_image(asset_dir, url));
    let news = yostar_news_sections(media.tabs);
    let banners = if news.is_empty() {
        Vec::new()
    } else {
        candidates
            .into_iter()
            .filter_map(|(img_url, link_url)| {
                Some(NewsBanner {
                    image: read_catalog_image(asset_dir, &img_url)?,
                    url: link_url,
                })
            })
            .collect()
    };
    Ok(LauncherMedia {
        background,
        banners,
        news,
    })
}

fn normalize_yostar_tab_label(raw: &str) -> String {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && trimmed.is_ascii() {
        trimmed.to_ascii_uppercase()
    } else {
        trimmed.to_owned()
    }
}

fn yostar_news_sections(tabs: Vec<griffr_yostar_api::YostarPublicNewsTab>) -> Vec<NewsSection> {
    let mut sections = Vec::new();
    for tab in tabs {
        let items = tab
            .rows
            .into_iter()
            .map(|row| NewsItem {
                id: row.id.to_string(),
                text: strip_html_tags(&row.title),
                date_label: row.publish_time.and_then(format_unix_ms_i64),
                url: safe_external_url(&row.link),
            })
            .filter(|item| !item.text.is_empty())
            .collect::<Vec<_>>();
        let tab_name = normalize_yostar_tab_label(&tab.tab.label);
        if !items.is_empty() && !tab_name.is_empty() {
            sections.push(NewsSection { tab_name, items });
        }
    }
    sections
}

/// Replay public media for the given target and request language from a
/// captured batch. Images are verified locally using the live media rules.
pub fn launcher_media_from_batch_bytes(
    target: &GameTarget,
    locale: MediaLocale,
    batch_bytes: &[u8],
    asset_dir: &Path,
) -> Result<LauncherMedia> {
    let GameTarget::Hypergryph { region, .. } = target else {
        return Ok(LauncherMedia::default());
    };
    let response: griffr_hypergryph_api::BatchResponse = serde_json::from_slice(batch_bytes)?;
    let mut banners = None;
    let mut announcements = None;
    let mut background = None;
    for proxy_response in response.responses {
        match proxy_response {
            griffr_hypergryph_api::ProxyResponse::GetBanner { rsp } => banners = rsp,
            griffr_hypergryph_api::ProxyResponse::GetAnnouncement { rsp } => announcements = rsp,
            griffr_hypergryph_api::ProxyResponse::GetMainBgImage { rsp } => background = rsp,
            _ => {}
        }
    }
    let background = background.and_then(|rsp| {
        let art = rsp.main_bg_image;
        read_media_image(asset_dir, &art.url, &art.md5)
    });
    let news = if locale.for_region(*region).is_some() {
        news_sections(announcements)
    } else {
        Vec::new()
    };
    let banners = if news.is_empty() {
        Vec::new()
    } else {
        banners
            .map(|rsp| {
                rsp.banners
                    .into_iter()
                    .filter_map(|banner| {
                        Some(NewsBanner {
                            image: read_media_image(asset_dir, &banner.url, &banner.md5)?,
                            url: (!banner.need_token)
                                .then(|| safe_external_url(&banner.jump_url))
                                .flatten(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    Ok(LauncherMedia {
        background,
        banners,
        news,
    })
}

fn read_media_image(asset_dir: &Path, url: &str, md5: &str) -> Option<PathBuf> {
    let ty = image_type(url, md5).ok()?;
    let digest = md5.to_ascii_lowercase();
    let path = asset_dir.join(format!("{digest}.{ty}"));
    let data = std::fs::read(&path).ok()?;
    verified_image(&data, &digest, ty).then_some(path)
}

fn read_catalog_image(asset_dir: &Path, url: &str) -> Option<PathBuf> {
    let ty = public_image_type(url).ok()?;
    let key = griffr_core::to_hex(&Sha256::digest(url.as_bytes()));
    let path = asset_dir.join(format!("{key}.{ty}"));
    let data = std::fs::read(&path).ok()?;
    (data.len() <= MEDIA_LIMIT && verified_image_signature(&data, ty)).then_some(path)
}

async fn cache_catalog_image(url: &str, cache: &Path, offline: bool) -> Result<PathBuf> {
    let ty = public_image_type(url)?;
    let key = griffr_core::to_hex(&Sha256::digest(url.as_bytes()));
    let name = format!("{key}.{ty}");
    cache_verified_image(url, cache, &name, MEDIA_LIMIT, offline, move |data| {
        data.len() <= MEDIA_LIMIT && verified_image_signature(data, ty)
    })
    .await
}

fn news_sections(
    announcements: Option<griffr_hypergryph_api::AnnouncementResponse>,
) -> Vec<NewsSection> {
    let mut sections = Vec::new();
    if let Some(announcements) = announcements {
        for tab in announcements.tabs {
            let items = tab
                .announcements
                .into_iter()
                .map(|item| {
                    let text = strip_html_tags(&item.content);
                    let url = if item.need_token {
                        None
                    } else {
                        safe_external_url(&item.jump_url)
                    };
                    NewsItem {
                        id: item.id,
                        text,
                        date_label: format_unix_ms(&item.start_ts),
                        url,
                    }
                })
                .filter(|item| !item.text.is_empty())
                .collect::<Vec<_>>();
            if !items.is_empty() && !tab.tab_name.trim().is_empty() {
                sections.push(NewsSection {
                    tab_name: tab.tab_name,
                    items,
                });
            }
        }
    }
    sections
}

/// Cache a provider-issued static background or banner with its advertised digest.
pub async fn cache_media_image(url: &str, digest: &str, cache: &Path) -> Result<PathBuf> {
    let ty = image_type(url, digest)?;
    let digest = digest.to_ascii_lowercase();
    let name = format!("{digest}.{ty}");
    cache_verified_image(url, cache, &name, MEDIA_LIMIT, false, move |data| {
        verified_image(data, &digest, ty)
    })
    .await
}

struct IconSource {
    url: &'static str,
    sha256: &'static str,
}

fn game_icon_source(game: &GameId) -> Option<IconSource> {
    match game.as_str() {
        "arknights" => Some(IconSource {
            url: "https://is1-ssl.mzstatic.com/image/thumb/Purple211/v4/25/e0/a8/25e0a896-fda6-db47-ae50-db5f7207c030/AppIcon-1x_U007emarketing-0-8-0-85-220-0.png/128x128bb.png",
            sha256: "c607da1799a8a7c02a36ed7203fa3c7105a810cfa05039f1527318c0632cc796",
        }),
        "endfield" => Some(IconSource {
            url: "https://web-static.hg-cdn.com/gryphline/v2/_next/static/assets/avatar-endfield-de187094..png",
            sha256: "3322bc5fa2cf4cb42bca81590b78275012e4a33600bbe94582be2f911615af3d",
        }),
        _ => None,
    }
}

/// A verified, cached game identity image and its canonical provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CachedGameIcon {
    pub path: PathBuf,
    pub source_url: &'static str,
    pub sha256: &'static str,
}

pub async fn fetch_game_icon(
    game: &GameId,
    cache_dir: &Path,
    offline: bool,
) -> Result<CachedGameIcon> {
    let source = game_icon_source(game).context("No official identity asset defined for game")?;
    let name = format!("{}.png", source.sha256);
    let expected = source.sha256;
    let path = cache_verified_image(
        source.url,
        cache_dir,
        &name,
        ICON_LIMIT,
        offline,
        move |data| verified_icon(data, expected),
    )
    .await?;
    Ok(CachedGameIcon {
        path,
        source_url: source.url,
        sha256: source.sha256,
    })
}

fn public_image_type(url: &str) -> Result<&'static str> {
    if !PUBLIC_MEDIA_ORIGINS
        .iter()
        .any(|origin| url.starts_with(origin))
    {
        bail!("Unrecognized public launcher media URL");
    }
    let path = url.split(['?', '#']).next().unwrap_or_default();
    if path.ends_with(".png") {
        Ok("png")
    } else if path.ends_with(".webp") {
        Ok("webp")
    } else if path.ends_with(".jpg") || path.ends_with(".jpeg") {
        Ok("jpg")
    } else {
        bail!("Unsupported launcher background type")
    }
}

fn image_type(url: &str, digest: &str) -> Result<&'static str> {
    if digest.len() != 32 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("Unrecognized public launcher media URL or digest");
    }
    public_image_type(url)
}

fn verified_image_signature(data: &[u8], ty: &str) -> bool {
    match ty {
        "png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "webp" => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"),
        "jpg" => data.starts_with(b"\xff\xd8\xff"),
        _ => false,
    }
}

fn verified_image(data: &[u8], digest: &str, ty: &str) -> bool {
    verified_image_signature(data, ty)
        && data.len() <= MEDIA_LIMIT
        && griffr_core::to_hex(&Md5::digest(data)).eq_ignore_ascii_case(digest)
}

fn verified_icon(data: &[u8], expected: &str) -> bool {
    data.len() <= ICON_LIMIT
        && data.starts_with(b"\x89PNG\r\n\x1a\n")
        && griffr_core::to_hex(&Sha256::digest(data)) == expected
}

async fn cache_verified_image(
    url: &str,
    dir: &Path,
    name: &str,
    limit: usize,
    offline: bool,
    verify: impl Fn(&[u8]) -> bool + Clone + Send + 'static,
) -> Result<PathBuf> {
    let target = dir.join(name);
    if !offline {
        compio::fs::create_dir_all(dir)
            .await
            .context("Create launcher media cache")?;
    }
    let cached = target.clone();
    let verify_cached = verify.clone();
    let ok = compio::runtime::spawn_blocking(move || {
        let Ok(meta) = std::fs::symlink_metadata(&cached) else {
            return false;
        };
        if !meta.file_type().is_file() || meta.len() > limit as u64 {
            return false;
        }
        std::fs::read(cached).is_ok_and(|bytes| verify_cached(&bytes))
    })
    .await
    .map_err(|_| anyhow::anyhow!("Media cache inspection failed"))?;
    if ok {
        return Ok(target);
    }
    if offline {
        bail!("Verified local media not available");
    }
    let client = cyper::Client::builder()
        .redirect(cyper::redirect::Policy::none())
        .build()?;
    let response = client.get(url)?.send().await?;
    if !response.status().is_success() {
        bail!("Public media request failed: {}", response.status());
    }
    let stream = response.bytes_stream();
    futures_util::pin_mut!(stream);
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if data.len().saturating_add(chunk.len()) > limit {
            bail!("Launcher image exceeds size limit");
        }
        data.extend_from_slice(&chunk);
    }
    if !verify(&data) {
        bail!("Launcher media verification failed");
    }
    let destination = target.clone();
    compio::runtime::spawn_blocking(move || {
        crate::task_pool::fs_ops::write_atomic_bytes(&destination, &data)
    })
    .await
    .map_err(|_| anyhow::anyhow!("Media cache write interrupted"))??;
    Ok(target)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn url_safety_blocks_non_https_and_credentials() {
        assert!(safe_external_url("https://www.gryphline.com/news/1").is_some());
        assert!(safe_external_url("http://example.com/news").is_none());
        assert!(safe_external_url("javascript:alert(1)").is_none());
        assert!(safe_external_url("file:///C:/Windows/notepad.exe").is_none());
        assert!(safe_external_url("https://user:pw@example.com/a").is_none());
        assert_eq!(
            strip_html_tags("<h1>Patch</h1><p>Live <b>now</b></p>"),
            "Patch Live now"
        );
    }

    #[test]
    fn news_omits_empty_tabs_and_token_bound_links() {
        let response = serde_json::from_value(serde_json::json!({
            "data_version": "",
            "tabs": [
                { "tabName": "News", "announcements": [] },
                { "tabName": "Events", "announcements": [
                    { "id": "1", "content": "<p>Event</p>", "start_ts": "0",
                      "jump_url": "https://example.com/event", "need_token": true },
                    { "id": "2", "content": "<p> </p>", "start_ts": "",
                      "jump_url": "", "need_token": false }
                ] }
            ]
        }))
        .unwrap();
        let sections = news_sections(Some(response));
        assert_eq!(sections.len(), 1);
        assert_eq!(sections[0].tab_name, "Events");
        assert_eq!(sections[0].items.len(), 1);
        assert_eq!(sections[0].items[0].text, "Event");
        assert_eq!(sections[0].items[0].url, None);
        assert_eq!(
            MediaLocale::TraditionalChinese.for_region(RegionId::Sg),
            Some("zh-tw")
        );
        assert_eq!(
            MediaLocale::TraditionalChinese.for_region(RegionId::Cn),
            None
        );
    }

    #[test]
    fn batch_replay_retains_all_verified_banners_in_order() {
        let dir = tempfile::tempdir().unwrap();
        let png_a = b"\x89PNG\r\n\x1a\nfirst-banner";
        let png_c = b"\x89PNG\r\n\x1a\nthird-banner";
        let md5_a = griffr_core::to_hex(&Md5::digest(png_a));
        let md5_b = "00000000000000000000000000000000";
        let md5_c = griffr_core::to_hex(&Md5::digest(png_c));
        std::fs::write(dir.path().join(format!("{md5_a}.png")), png_a).unwrap();
        std::fs::write(dir.path().join(format!("{md5_c}.png")), png_c).unwrap();
        let target = GameTarget::hypergryph(
            GameId::ENDFIELD,
            RegionId::Sg,
            griffr_core::ChannelPair::new(griffr_core::ChannelId::SG_OFFICIAL, None),
        )
        .unwrap();
        let batch = serde_json::json!({
            "proxy_rsps": [
                {
                    "kind": "get_banner",
                    "get_banner_rsp": {
                        "data_version": "1",
                        "banners": [
                            {
                                "id": "1",
                                "url": "https://gl-utils-public.hg-cdn.com/a.png",
                                "md5": md5_a,
                                "jump_url": "https://endfield.gryphline.com/news/1",
                                "need_token": false
                            },
                            {
                                "id": "2",
                                "url": "https://gl-utils-public.hg-cdn.com/missing.png",
                                "md5": md5_b,
                                "jump_url": "https://endfield.gryphline.com/news/2",
                                "need_token": false
                            },
                            {
                                "id": "3",
                                "url": "https://gl-utils-public.hg-cdn.com/c.png",
                                "md5": md5_c,
                                "jump_url": "https://endfield.gryphline.com/news/3",
                                "need_token": true
                            }
                        ]
                    }
                },
                {
                    "kind": "get_announcement",
                    "get_announcement_rsp": {
                        "data_version": "1",
                        "tabs": [
                            {
                                "tabName": "Notices",
                                "announcements": [
                                    {
                                        "id": "10",
                                        "content": "Notice",
                                        "start_ts": "0",
                                        "jump_url": "https://endfield.gryphline.com/news/10",
                                        "need_token": false
                                    }
                                ]
                            }
                        ]
                    }
                }
            ]
        });
        let media = launcher_media_from_batch_bytes(
            &target,
            MediaLocale::English,
            &serde_json::to_vec(&batch).unwrap(),
            dir.path(),
        )
        .unwrap();
        assert_eq!(media.banners.len(), 2);
        assert!(media.banners[0].image.ends_with(format!("{md5_a}.png")));
        assert_eq!(
            media.banners[0].url.as_deref(),
            Some("https://endfield.gryphline.com/news/1")
        );
        assert!(media.banners[1].image.ends_with(format!("{md5_c}.png")));
        assert_eq!(media.banners[1].url, None);

        let no_news = serde_json::json!({
            "proxy_rsps": [batch["proxy_rsps"][0].clone()]
        });
        let empty = launcher_media_from_batch_bytes(
            &target,
            MediaLocale::English,
            &serde_json::to_vec(&no_news).unwrap(),
            dir.path(),
        )
        .unwrap();
        assert!(empty.banners.is_empty());
    }

    #[test]
    #[ignore = "live public media API check"]
    fn live_fetch_news_endfield_sg_returns_real_items() {
        let target = GameTarget::hypergryph(
            GameId::ENDFIELD,
            RegionId::Sg,
            griffr_core::ChannelPair::new(griffr_core::ChannelId::SG_OFFICIAL, None),
        )
        .unwrap();
        let cache = tempfile::tempdir().unwrap();
        let rt = compio::runtime::Runtime::new().unwrap();
        let sections = rt
            .block_on(fetch_launcher_media(
                &target,
                MediaLocale::English,
                cache.path(),
            ))
            .unwrap()
            .news;
        assert!(!sections.is_empty(), "expected non-empty announcement tabs");
        let total: usize = sections.iter().map(|s| s.items.len()).sum();
        assert!(total > 0, "expected real news items");
        for section in &sections {
            for item in &section.items {
                assert!(!item.text.contains('<'));
                if let Some(url) = &item.url {
                    assert!(url.starts_with("https://"));
                }
            }
        }
        println!(
            "tabs={} items={} first={}",
            sections.len(),
            total,
            sections[0].items[0].text
        );
    }
}
