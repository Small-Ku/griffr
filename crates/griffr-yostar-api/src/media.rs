//! Unauthenticated public media adapter for official YoStar Arknights websites.
//!
//! Uses only the public, cookie-free CMS JSON endpoints served directly by each
//! region's official website (`arknights.global`, `arknights.jp`, `arknights.kr`).
//! Never attaches launcher `Authorization` headers and never substitutes another
//! region's artwork or announcements when a region's feed is empty.

use serde::{Deserialize, Serialize};

use crate::{yostar_arknights_target, Error, Result};
use griffr_core::RegionId;

/// Official YoStar public static CDN origin serving website news and gallery media.
pub const YOSTAR_PUBLIC_MEDIA_ORIGIN: &str = "https://webusstatic.yo-star.com/";

const NEWS_PAGE_SIZE: usize = 6;
const GALLERY_PAGE_SIZE: usize = 1;

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct YostarMediaEnvelope<T> {
    pub code: i64,
    #[serde(default)]
    pub message: Option<String>,
    pub data: T,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct YostarNewsType {
    pub label: String,
    pub value: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct YostarNewsPage {
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub rows: Vec<YostarNewsRow>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct YostarNewsRow {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default, rename = "type")]
    pub category: String,
    #[serde(default)]
    pub publish_time: Option<i64>,
    #[serde(default)]
    pub big_image: String,
    #[serde(default)]
    pub small_image: String,
    #[serde(default)]
    pub link: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct YostarGalleryPage {
    #[serde(default)]
    pub count: usize,
    #[serde(default)]
    pub rows: Vec<YostarGalleryRow>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct YostarGalleryRow {
    pub id: i64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub image1: String,
    #[serde(default)]
    pub image2: String,
    #[serde(default)]
    pub image3: String,
    #[serde(default)]
    pub image4: String,
    #[serde(default)]
    pub small_image: String,
}

impl YostarGalleryRow {
    /// Returns the first non-empty full-resolution wallpaper URL.
    pub fn preferred_image(&self) -> Option<&str> {
        [&self.image1, &self.image2, &self.image3, &self.image4]
            .into_iter()
            .map(String::as_str)
            .find(|url| !url.trim().is_empty())
    }
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct YostarPublicNewsTab {
    pub tab: YostarNewsType,
    pub rows: Vec<YostarNewsRow>,
}

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
pub struct YostarPublicMedia {
    pub region: RegionId,
    pub source_origin: String,
    #[serde(default)]
    pub tabs: Vec<YostarPublicNewsTab>,
    #[serde(default)]
    pub background_url: Option<String>,
}

async fn get_public_json<T: for<'de> Deserialize<'de>>(
    client: &cyper::Client,
    url: &str,
) -> Result<T> {
    let response = client
        .get(url)
        .map_err(|error| Error::Message {
            context: "YoStar public media error: ",
            detail: format!("failed to build request for {url}: {error}"),
        })?
        .send()
        .await
        .map_err(|error| Error::Message {
            context: "YoStar public media error: ",
            detail: format!("request to {url} failed: {error}"),
        })?;
    let status = response.status();
    if !status.is_success() {
        return Err(Error::Message {
            context: "YoStar public media error: ",
            detail: format!("{url} returned {status}"),
        });
    }
    let envelope: YostarMediaEnvelope<T> =
        response.json().await.map_err(|error| Error::Message {
            context: "YoStar public media error: ",
            detail: format!("failed to decode response from {url}: {error}"),
        })?;
    if envelope.code != 0 {
        let detail = envelope
            .message
            .unwrap_or_else(|| "no server message".to_string());
        return Err(Error::Message {
            context: "YoStar public media error: ",
            detail: format!("{url} returned API code {}: {detail}", envelope.code),
        });
    }
    Ok(envelope.data)
}

/// Fetches unauthenticated public news and gallery wallpaper metadata for the
/// given YoStar Arknights region from its own official website.
///
/// If a region's official endpoint returns empty lists (as observed for KR on
/// December 30, 2026), empty `tabs` and `background_url: None` are returned
/// verbatim without cross-region fallback.
pub async fn fetch_yostar_public_media(region: RegionId) -> Result<YostarPublicMedia> {
    let target = yostar_arknights_target(region).ok_or_else(|| Error::Message {
        context: "YoStar public media error: ",
        detail: format!("region {region} is not a YoStar Arknights deployment"),
    })?;
    let origin = target.website_origin;
    let client = cyper::Client::builder()
        .redirect(cyper::redirect::Policy::none())
        .build()?;

    let types_url = format!("{origin}/api/resource/news/type");
    let news_types: Vec<YostarNewsType> = get_public_json(&client, &types_url).await?;

    let mut tabs = Vec::new();
    for tab in news_types {
        if tab.value.trim().is_empty() || tab.label.trim().is_empty() {
            continue;
        }
        let mut url =
            url::Url::parse(&format!("{origin}/api/resource/news/list")).map_err(|error| {
                Error::Message {
                    context: "YoStar public media error: ",
                    detail: format!("invalid news list URL: {error}"),
                }
            })?;
        url.query_pairs_mut()
            .append_pair("index", "1")
            .append_pair("size", &NEWS_PAGE_SIZE.to_string())
            .append_pair("type", &tab.value);
        let page: YostarNewsPage = get_public_json(&client, url.as_str()).await?;
        if !page.rows.is_empty() {
            tabs.push(YostarPublicNewsTab {
                tab,
                rows: page.rows,
            });
        }
    }

    let gallery_url =
        format!("{origin}/api/resource/gallery/list?index=1&size={GALLERY_PAGE_SIZE}");
    let background_url = get_public_json::<YostarGalleryPage>(&client, &gallery_url)
        .await
        .ok()
        .and_then(|page| {
            page.rows
                .into_iter()
                .find_map(|row| row.preferred_image().map(str::to_string))
        });

    Ok(YostarPublicMedia {
        region,
        source_origin: origin.to_string(),
        tabs,
        background_url,
    })
}
