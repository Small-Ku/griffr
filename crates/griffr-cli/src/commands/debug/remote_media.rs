use std::path::PathBuf;

use anyhow::{bail, Context, Result};
use futures_util::StreamExt;
use griffr_core::{ChannelPair, GameId, RegionId};
use griffr_hypergryph_api::client::ApiClient;
use md5::{Digest, Md5};
use serde_json::{json, Value};
use sha2::Sha256;

use super::vfs_support::emit_json;
use crate::GlobalOptions;

fn media_to_json(
    game_id: GameId,
    region_id: RegionId,
    channel_id: ChannelPair,
    language: &str,
    media: &griffr_hypergryph_api::client::MediaResponse,
) -> Value {
    json!({
        "game": game_id.to_string(),
        "region": region_id.to_string(),
        "channel": channel_id.channel().to_string(),
        "sub_channel": channel_id.sub_channel().to_string(),
        "language": language,
        "banners": media.banners.as_ref().map(|b| {
            json!({
                "data_version": b.data_version,
                "items": b.banners.iter().map(|item| {
                    json!({
                        "id": item.id,
                        "url": item.url,
                        "md5": item.md5,
                        "jump_url": item.jump_url,
                        "need_token": item.need_token,
                    })
                }).collect::<Vec<_>>()
            })
        }),
        "announcements": media.announcements.as_ref().map(|a| {
            json!({
                "data_version": a.data_version,
                "tabs": a.tabs.iter().map(|tab| {
                    json!({
                        "tab_name": tab.tab_name,
                        "announcements": tab.announcements.iter().map(|item| {
                            json!({
                                "id": item.id,
                                "content": item.content,
                                "jump_url": item.jump_url,
                                "start_ts": item.start_ts,
                                "need_token": item.need_token,
                            })
                        }).collect::<Vec<_>>()
                    })
                }).collect::<Vec<_>>()
            })
        }),
        "background": media.background.as_ref().map(|bg| {
            json!({
                "data_version": bg.data_version,
                "main_bg_image": {
                    "url": bg.main_bg_image.url,
                    "md5": bg.main_bg_image.md5,
                    "video_url": bg.main_bg_image.video_url,
                }
            })
        }),
        "sidebar": media.sidebar.as_ref().map(|s| {
            json!({
                "data_version": s.data_version,
                "items": s.sidebars.iter().map(|item| {
                    json!({
                        "display_type": item.display_type,
                        "media": item.media,
                        "pic": item.pic.as_ref().map(|pic| json!({
                            "url": pic.url,
                            "md5": pic.md5,
                            "description": pic.description,
                        })),
                        "jump_url": item.jump_url,
                        "sidebar_labels": item.sidebar_labels.iter().map(|label| {
                            json!({
                                "content": label.content,
                                "jump_url": label.jump_url,
                            })
                        }).collect::<Vec<_>>(),
                        "grid_info": item.grid_info,
                        "need_token": item.need_token,
                    })
                }).collect::<Vec<_>>()
            })
        }),
    })
}

pub async fn api_get_media(
    game_id: GameId,
    region_id: RegionId,
    channel_id: ChannelPair,
    overrides: crate::ApiTargetOverrideArgs,
    language: String,
    output: Option<PathBuf>,
    _opts: GlobalOptions,
) -> Result<()> {
    let api_client = ApiClient::new()?;
    let target = griffr_hypergryph_api::resolve_api_target(
        &game_id,
        region_id,
        &channel_id,
        &overrides.into(),
    )?;
    let payload = api_client.get_media_raw(&target, &language).await?;
    emit_json(output, payload).await
}

pub async fn fetch_media(
    game_id: GameId,
    region_id: RegionId,
    channel_id: ChannelPair,
    overrides: crate::ApiTargetOverrideArgs,
    language: String,
    output: Option<PathBuf>,
    background_cache: Option<PathBuf>,
    _opts: GlobalOptions,
) -> Result<()> {
    let api_client = ApiClient::new()?;
    let target = griffr_hypergryph_api::resolve_api_target(
        &game_id,
        region_id,
        &channel_id,
        &overrides.into(),
    )?;
    let media = api_client.get_media(&target, &language).await?;
    let mut payload = media_to_json(game_id, region_id, channel_id, &language, &media);
    if let Some(dir) = background_cache {
        match media.background.as_ref() {
            Some(bg) => {
                match cache_background(&bg.main_bg_image.url, &bg.main_bg_image.md5, dir).await {
                    Ok(path) => payload["cached_background"] = json!(path),
                    Err(error) => payload["background_error"] = json!(error.to_string()),
                }
            }
            None => payload["background_error"] = json!("No static background offered"),
        }
    }
    emit_json(output, payload).await
}

const MEDIA_LIMIT: usize = 16 * 1024 * 1024;
// Provider-issued static background origins for CN Hypergryph and global
// GRYPHLINE respectively. Keep exact HTTPS authorities; redirects stay disabled.
const PUBLIC_MEDIA_ORIGINS: [&str; 2] = [
    "https://hg-utils-public.hycdn.cn/",
    "https://gl-utils-public.hg-cdn.com/",
];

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

async fn cache_background(url: &str, digest: &str, dir: PathBuf) -> Result<PathBuf> {
    let ty = image_type(url, digest)?;
    let expected = digest.to_owned();
    let name = format!("{}.{}", digest.to_ascii_lowercase(), ty);
    cache_verified_image(url, dir, &name, MEDIA_LIMIT, false, move |data| {
        verified_image(data, &expected, ty)
    })
    .await
}

const ICON_LIMIT: usize = 256 * 1024;
struct IconSource {
    page: &'static str,
    url: &'static str,
    sha256: &'static str,
}
fn game_icon_source(game: &GameId) -> Option<IconSource> {
    match game.as_str(){
        // Official Arknights global site declares this favicon. Despite .ico,
        // observed response is PNG of the Rhodes Island emblem.
        "arknights"=>Some(IconSource{
            page:"https://arknights.global/",
            url:"https://webusstatic.yo-star.com/arknights-us/arknights-us-website/main/h5/favicon.ico",
            sha256:"7244bfe2a7f62a47f8a74392a9146f23ebdc2d51c0c910f720f28c23579b5d9e",
        }),
        // GRYPHLINE product page's public avatar-endfield asset; discovered
        // through its HTML-referenced Webpack bundle, not from a local launcher.
        "endfield"=>Some(IconSource{
            page:"https://www.gryphline.com/en-us/products/endfield",
            url:"https://web-static.hg-cdn.com/gryphline/v2/_next/static/assets/avatar-endfield-de187094..png",
            sha256:"3322bc5fa2cf4cb42bca81590b78275012e4a33600bbe94582be2f911615af3d",
        }),
        _=>None,
    }
}
fn verified_icon(data: &[u8], expected: &str) -> bool {
    data.len() <= ICON_LIMIT
        && data.starts_with(b"\x89PNG\r\n\x1a\n")
        && griffr_core::to_hex(&Sha256::digest(data)) == expected
}
pub async fn game_icon(game: GameId, dir: PathBuf, offline: bool) -> Result<()> {
    let source = game_icon_source(&game).context("No official identity asset defined for game")?;
    let name = format!("{}.png", source.sha256);
    let expected = source.sha256;
    let path = cache_verified_image(source.url, dir, &name, ICON_LIMIT, offline, move |data| {
        verified_icon(data, expected)
    })
    .await?;
    emit_json(None,json!({"game":game,"source_page":source.page,"source_url":source.url,"sha256":source.sha256,"cached_icon":path})).await
}

async fn cache_verified_image(
    url: &str,
    dir: PathBuf,
    name: &str,
    limit: usize,
    offline: bool,
    verify: impl Fn(&[u8]) -> bool + Clone + Send + 'static,
) -> Result<PathBuf> {
    let target = dir.join(name);
    if !offline {
        compio::fs::create_dir_all(&dir)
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
        bail!("Verified local media not available")
    }
    let client = cyper::Client::builder()
        .redirect(cyper::redirect::Policy::none())
        .build()?;
    let response = client.get(url)?.send().await?;
    if !response.status().is_success() {
        bail!("Public media request failed: {}", response.status())
    }
    let stream = response.bytes_stream();
    futures_util::pin_mut!(stream);
    let mut data = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        if data.len().saturating_add(chunk.len()) > limit {
            bail!("Launcher image exceeds size limit")
        }
        data.extend_from_slice(&chunk);
    }
    if !verify(&data) {
        bail!("Launcher media verification failed")
    }
    let temp = dir.join(format!(".{}.{}.tmp", name, std::process::id()));
    compio::fs::write(&temp, data).await.0?;
    if let Err(e) = compio::fs::rename(&temp, &target).await {
        let _ = compio::fs::remove_file(&temp).await;
        return Err(e.into());
    }
    Ok(target)
}

#[cfg(test)]
mod background_tests {
    use super::*;
    #[test]
    fn fixed_icon_provenance_and_digest_validation() {
        let ak = game_icon_source(&GameId::ARKNIGHTS).unwrap();
        let ef = game_icon_source(&GameId::ENDFIELD).unwrap();
        assert!(ak.url.starts_with("https://webusstatic.yo-star.com/"));
        assert!(ef.url.starts_with("https://web-static.hg-cdn.com/"));
        assert!(game_icon_source(&GameId::new("unknown")).is_none());
        assert_eq!(ak.sha256.len(), 64);
        assert_ne!(ak.sha256, ef.sha256);
        let image = b"\x89PNG\r\n\x1a\nfixture";
        let digest = griffr_core::to_hex(&Sha256::digest(image));
        assert!(verified_icon(image, &digest));
        assert!(!verified_icon(b"\x89PNG\r\n\x1a\nmodified", &digest));
        assert!(!verified_icon(
            b"not PNG",
            &griffr_core::to_hex(&Sha256::digest(b"not PNG"))
        ));
    }
    #[test]
    fn public_background_authenticity_and_scope() {
        let image = b"\x89PNG\r\n\x1a\nfixture";
        let digest = griffr_core::to_hex(&Md5::digest(image));
        assert_eq!(
            image_type("https://hg-utils-public.hycdn.cn/a.png", &digest).unwrap(),
            "png"
        );
        // Global launcher uses an opaque CDN object key, not the published MD5.
        assert_eq!(
            image_type(
                "https://gl-utils-public.hg-cdn.com/hg-utils/prod/key/b7/c2/object.webp",
                &digest
            )
            .unwrap(),
            "webp"
        );
        assert!(image_type("https://gl-utils-public.hg-cdn.com.evil/a.webp", &digest).is_err());
        assert!(image_type(
            "https://gl-utils-public.hg-cdn.com@evil.test/a.webp",
            &digest
        )
        .is_err());
        assert!(image_type("http://gl-utils-public.hg-cdn.com/a.webp", &digest).is_err());
        assert!(image_type("https://gl-utils-public.hg-cdn.com/a.webp", "invalid").is_err());
        assert!(image_type("https://hg-utils-public.hycdn.cn.evil/a.png", &digest).is_err());
        assert!(image_type("http://hg-utils-public.hycdn.cn/a.png", &digest).is_err());
        assert!(image_type("https://hg-utils-public.hycdn.cn/a.mp4", &digest).is_err());
        assert!(verified_image(image, &digest, "png"));
        assert!(!verified_image(image, &digest, "webp"));
        assert!(!verified_image(b"\x89PNG\r\n\x1a\ncorrupt", &digest, "png"));
    }
}
