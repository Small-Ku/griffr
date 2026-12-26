//! Verified public launcher media cache and authenticated-source news API.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use griffr_core::{ChannelPair, GameId, RegionId};
use griffr_hypergryph_api::client::ApiClient;
use md5::{Digest, Md5};
use sha2::Sha256;

use crate::local_report::LocalInstallInfo;

const MEDIA_LIMIT: usize = 16 * 1024 * 1024;
const ICON_LIMIT: usize = 256 * 1024;
const PUBLIC_MEDIA_ORIGINS: [&str; 2] = [
    "https://hg-utils-public.hycdn.cn/",
    "https://gl-utils-public.hg-cdn.com/",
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
    let dt = DateTime::<Utc>::from_timestamp_millis(millis)?;
    Some(dt.format("%Y-%m-%d").to_string())
}

pub fn safe_external_url(raw: &str) -> Option<String> {
    let parsed = url::Url::parse(raw).ok()?;
    if parsed.scheme() != "https" || !parsed.username().is_empty() || parsed.password().is_some() {
        return None;
    }
    parsed.host_str()?;
    Some(parsed.to_string())
}

async fn local_media(
    local: &LocalInstallInfo,
) -> Result<griffr_hypergryph_api::client::MediaResponse> {
    if local.backend != "hypergryph" {
        bail!("Official news API is only available for Hypergryph/Gryphline installs");
    }
    let game: GameId = local.game.as_deref().context("Unknown game")?.parse()?;
    let region: RegionId = local.region.as_deref().context("Missing region")?.parse()?;
    let channels = ChannelPair::parse(region, local.channel.clone(), local.sub_channel.clone())?;
    let target =
        griffr_hypergryph_api::resolve_api_target(&game, region, &channels, &Default::default())?;
    let language = if region == RegionId::Cn {
        "zh-cn"
    } else {
        "en-us"
    };
    Ok(ApiClient::new()?.get_media(&target, language).await?)
}

pub async fn fetch_news(local: &LocalInstallInfo) -> Result<Vec<NewsSection>> {
    let media = local_media(local).await?;
    let mut sections = Vec::new();
    if let Some(announcements) = media.announcements {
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
            sections.push(NewsSection {
                tab_name: tab.tab_name,
                items,
            });
        }
    }
    Ok(sections)
}

pub async fn fetch_background_cache(
    local: &LocalInstallInfo,
    cache_dir: &Path,
) -> Result<Option<PathBuf>> {
    if local.backend != "hypergryph" {
        return Ok(None);
    }
    let media = local_media(local).await?;
    let Some(bg) = media.background else {
        return Ok(None);
    };
    let ty = image_type(&bg.main_bg_image.url, &bg.main_bg_image.md5)?;
    let name = format!("{}.{}", bg.main_bg_image.md5.to_ascii_lowercase(), ty);
    let expected = bg.main_bg_image.md5.clone();
    cache_verified_image(
        &bg.main_bg_image.url,
        cache_dir,
        &name,
        MEDIA_LIMIT,
        false,
        move |data| verified_image(data, &expected, ty),
    )
    .await
    .map(Some)
}

struct IconSource {
    url: &'static str,
    sha256: &'static str,
}

fn game_icon_source(game: &GameId) -> Option<IconSource> {
    match game.as_str() {
        "arknights" => Some(IconSource {
            url: "https://webusstatic.yo-star.com/arknights-us/arknights-us-website/main/h5/favicon.ico",
            sha256: "7244bfe2a7f62a47f8a74392a9146f23ebdc2d51c0c910f720f28c23579b5d9e",
        }),
        "endfield" => Some(IconSource {
            url: "https://web-static.hg-cdn.com/gryphline/v2/_next/static/assets/avatar-endfield-de187094..png",
            sha256: "3322bc5fa2cf4cb42bca81590b78275012e4a33600bbe94582be2f911615af3d",
        }),
        _ => None,
    }
}

pub async fn fetch_game_icon(game: &GameId, cache_dir: &Path, offline: bool) -> Result<PathBuf> {
    let source = game_icon_source(game).context("No official identity asset defined for game")?;
    let name = format!("{}.png", source.sha256);
    let expected = source.sha256;
    cache_verified_image(
        source.url,
        cache_dir,
        &name,
        ICON_LIMIT,
        offline,
        move |data| verified_icon(data, expected),
    )
    .await
}

fn image_type(url: &str, digest: &str) -> Result<&'static str> {
    if !PUBLIC_MEDIA_ORIGINS
        .iter()
        .any(|origin| url.starts_with(origin))
        || digest.len() != 32
        || !digest.bytes().all(|b| b.is_ascii_hexdigit())
    {
        bail!("Unrecognized public launcher media URL or digest");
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

fn verified_image(data: &[u8], digest: &str, ty: &str) -> bool {
    let signature = match ty {
        "png" => data.starts_with(b"\x89PNG\r\n\x1a\n"),
        "webp" => data.starts_with(b"RIFF") && data.get(8..12) == Some(b"WEBP"),
        "jpg" => data.starts_with(b"\xff\xd8\xff"),
        _ => false,
    };
    signature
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
    #[ignore = "live public media API check"]
    fn live_fetch_news_endfield_sg_returns_real_items() {
        let local = LocalInstallInfo {
            path: PathBuf::from("unused"),
            backend: "hypergryph".into(),
            version: Some("1.7.2".into()),
            region: Some("sg".into()),
            channel: Some("6".into()),
            sub_channel: Some("6".into()),
            game: Some("endfield".into()),
        };
        let rt = compio::runtime::Runtime::new().unwrap();
        let sections = rt.block_on(fetch_news(&local)).unwrap();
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
