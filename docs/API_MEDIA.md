# API_MEDIA — Web Resources, News, Banners

Part of the Hypergryph Official API Reference. See [`API.md`](API.md) for the full index.

---

## 1. Web Resources API (Media / News / UI)

All media resources are fetched through the batch API endpoint using `common_req` sub-requests.

### API Kinds

| Kind | Response Key | Purpose |
|------|-------------|---------|
| `get_banner` | `banner` | Carousel banner images with jump URLs |
| `get_announcement` | `announcement` | Game announcements grouped by tabs |
| `get_main_bg_image` | `main_bg_image` | Main launcher background image/video |
| `get_sidebar` | `sidebar` | Sidebar icons/links (community, wiki, etc.) |
| `get_single_ent` | `single_ent` | Single entry info (version page, etc.) |

---

## 2. Common Request

Media requests use these fields directly inside the corresponding `get_*_req` payload:

```json
{
  "appcode": "<app_code>",
  "language": "zh-cn | en-us | ja-jp | zh-tw | ko-kr | ...",
  "channel": "<channel_id>",
  "sub_channel": "<sub_channel_id>",
  "platform": "Windows",
  "source": "launcher"
}
```

### Endpoint

Media requests use the **web batch endpoint**:
```
CN: POST https://launcher.hypergryph.com/api/proxy/web/batch_proxy
OS: POST https://launcher.gryphline.com/api/proxy/web/batch_proxy
```

### Launcher locale and channel coverage

Read-only public gateway observations on December 29, 2026:

| Deployment | Language | Announcements | Banner |
|---|---|---|---|
| Global Endfield Official | `en-us`, `zh-cn`, `zh-tw` | Present | Present |
| Global Endfield Epic and Google Play | `en-us`, `zh-cn`, `zh-tw` | Present | Empty in the English batch |
| China Endfield Official | `zh-cn` | Present | Present |
| China Arknights Official | `zh-cn` | Present | Empty |
| China Endfield and Arknights Bilibili | `zh-cn` | Empty | Empty |
| China Official and Bilibili | `zh-tw` | Omitted in sampled batches | Empty |

The native launcher requests news in the chosen UI language when the
provider supports it. It can still use China channel artwork when the chosen
UI language has no corresponding feed. It retains every verified banner entry in
feed order (`LauncherMedia::banners`) rather than keeping only the first image.
A sparse response can omit an entire `get_*_rsp` payload. A bannerless feed uses
the card's full width.
The YoStar release provider has no equivalent launcher news endpoint in the
repository's observed protocol.

### YoStar public website media coverage

Read-only unauthenticated HTTPS observations on December 30, 2026 (no
launcher `Authorization` header, no cookies). The YoStar release gateway
(`api-launcher-{en,jp,kr}.yo-star.com`) has no observed launcher news
endpoint, so `griffr-yostar-api::fetch_yostar_public_media` reads each
region's own official website CMS endpoints directly:

| Region | Website origin | `GET /api/resource/news/type` | `GET /api/resource/news/list` | `GET /api/resource/gallery/list` | `GET /api/resource/home` |
|---|---|---|---|---|---|
| EN | `https://www.arknights.global` | `LATEST`, `event`, `contest` | Present (235 rows in `latest`; 1024x576 `bigImage`) | Present (216 rows; row 0 is 5760x3240 JPEG) | Portrait `mobileHome.homeImage` (750x1334; unused for desktop bg) |
| JP | `https://www.arknights.jp` | `LATEST`, `イベント`, `お知らせ`, `メンテナンス`, `アップデート` | Present (509 rows in `latest`; 1280x720 `bigImage`) | Present (70 rows; row 0 is 1920x1080 PNG) | Portrait `mobileHome.homeImage` (750x1334; unused for desktop bg) |
| KR | `https://arknights.kr` | `LATEST`, `event`, `contest` | Empty (`count: 0`, `rows: []` for all tabs and omitted `type`) | Empty (`count: 0`, `rows: []`) | Portrait `mobileHome.homeImage` (690x1036; unused for desktop bg) |

All referenced images are served from `https://webusstatic.yo-star.com/`
without MD5 digests in JSON, so Griffr caches them by URL SHA-256 and
verifies PNG/JPEG/WEBP signatures and the 16 MB size limit. When a region's
public feed is empty (KR), Griffr returns empty media rather than substituting
another region's or CN's artwork.

---

## 3. Banner Response

```json
{
  "kind": "get_banner",
  "get_banner_rsp": {
    "data_version": "",
    "banners": [
      {
        "id": "77",
        "url": "<image_url>",
        "md5": "<image_md5>",
        "jump_url": "<link_url>",
        "need_token": true
      }
    ]
  }
}
```

---

## 4. Announcement Response

```json
{
  "kind": "get_announcement",
  "get_announcement_rsp": {
    "data_version": "",
    "tabs": [
      {
        "tabName": "公告",
        "tab_id": "30",
        "announcements": [
          {
            "id": "133",
            "content": "公告标题",
            "jump_url": "<link_url>",
            "start_ts": "<unix_timestamp_ms>",
            "need_token": true
          }
        ]
      }
    ]
  }
}
```

Tab names vary by game/locale: `公告`, `活动`, `新闻`, `公告`, etc.

---

## 5. Background Image Response

```json
{
  "kind": "get_main_bg_image",
  "get_main_bg_image_rsp": {
    "data_version": "",
    "main_bg_image": {
      "url": "<image_url>",
      "md5": "<image_md5>",
      "video_url": "<video_url_or_empty_string>"
    }
  }
}
```

`video_url` is typically empty — the launcher uses the static image. The native launcher uses the still image in the selected game's home.

---

The native catalog queries the public unauthenticated `get_game_image`
request on `/api/proxy/web/batch_proxy` (`cover` and `bg` fields) separately
from home `get_main_bg_image`. Read-only observations on December 30, 2026:

| Deployment | `cover` | `bg` |
|---|---|---|
| Global Endfield Official (`6/6`, `en-us` / `zh-cn` / `zh-tw`) | empty string | empty string |
| Global Endfield (`6/0`, `6/101`, `en-us`) | empty string | empty string |
| China Endfield Official (`1/1`, `zh-cn`) & Bilibili (`2/2`, `zh-cn`) | empty string | empty string |
| China Arknights Official (`1/1`, `zh-cn`) | empty string | `https://hg-utils-public.hycdn.cn/hg-utils/prod/eppcsuwqpaueijqk/GzD1CpaWgmSq1wew/75/e6/75e6a3b6423c8a386094684810632044.webp` (HTTP 200, 3,975,154 B, `ETag`/`Content-MD5` `7F300382C41243D95CC6262875A5D5D2`) |
| China Arknights Bilibili (`2/2`, `zh-cn`) | empty string | `https://hg-utils-public.hycdn.cn/hg-utils/prod/eppcsuwqpaueijqk/GzD1CpaWgmSq1wew/87/5e/875e1944d4d12f7a91917f11390328f2.webp` (HTTP 200, 3,975,154 B, `ETag`/`Content-MD5` `7F300382C41243D95CC6262875A5D5D2`) |

Notice `get_game_image` returns no `md5` field in JSON and the URL filename stem
is not the file MD5. When `cover` or `bg` is empty or unavailable, the native
catalog keeps a calm game-themed fallback and never substitutes another game's
home `get_main_bg_image` or news banner artwork.

## 6. Sidebar Response

```json
{
  "kind": "get_sidebar",
  "get_sidebar_rsp": {
    "data_version": "",
    "sidebars": [
      {
        "display_type": "DisplayType_RESERVE",
        "media": "Bilibili",
        "pic": {
          "url": "<icon_url>",
          "md5": "<icon_md5>",
          "description": "<text>"
        },
        "jump_url": "<link_url>",
        "sidebar_labels": [
          {
            "content": "<label>",
            "jump_url": "<url>",
            "need_token": true
          }
        ],
        "grid_info": null,
        "need_token": true
      }
    ]
  }
}
```

Note: `pic` can be `null` for some sidebar items (e.g., Bilibili link without custom icon).

Sidebar entries typically link to: official website, social media, wiki, community forums, payment pages.

---

## 7. Single Entry Response

```json
{
  "kind": "get_single_ent",
  "single_ent": {
    "version_url": "<url>",
    "...": "..."
  }
}
```

**TODO**: The full structure of `single_ent` is not yet mapped. It may contain version history, changelog links, or other single-page content.

---

## 8. Archived Web Resources (from `ak-endfield-api-archive`)

The archive contains pre-fetched web resource responses at:
```
output/akEndfield/launcher/web/{channel}/{resource}/{locale}/latest.json
```

This is useful for:
- Testing the response parsing without hitting the live API
- Understanding the exact JSON schema with real data
- Offline development/testing
