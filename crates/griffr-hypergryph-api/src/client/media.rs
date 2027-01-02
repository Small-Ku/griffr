use super::requests::ApiClient;
use crate::types::{AnnouncementResponse, BannerResponse, MainBgImageResponse, SidebarResponse};
impl Default for ApiClient {
    fn default() -> Self {
        Self::new().expect("Failed to create default API client")
    }
}

/// Aggregated media response
#[derive(Debug, Clone, Default)]
pub struct MediaResponse {
    pub banners: Option<BannerResponse>,
    pub announcements: Option<AnnouncementResponse>,
    pub background: Option<MainBgImageResponse>,
    pub sidebar: Option<SidebarResponse>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_web_batch_keeps_the_available_media_parts() {
        use crate::{BatchResponse, ProxyResponse};
        let response: BatchResponse = serde_json::from_value(serde_json::json!({
            "proxy_rsps": [
                { "kind": "get_announcement" },
                { "kind": "get_sidebar", "get_sidebar_rsp": null },
                { "kind": "get_banner", "get_banner_rsp": { "data_version": "", "banners": [] } }
            ]
        }))
        .unwrap();
        assert!(matches!(
            response.responses[0],
            ProxyResponse::GetAnnouncement { rsp: None }
        ));
        assert!(matches!(
            response.responses[1],
            ProxyResponse::GetSidebar { rsp: None }
        ));
        assert!(matches!(
            response.responses[2],
            ProxyResponse::GetBanner { rsp: Some(_) }
        ));
    }

    #[test]
    fn test_api_client_creation() {
        let client = ApiClient::new();
        assert!(client.is_ok());
    }
}
