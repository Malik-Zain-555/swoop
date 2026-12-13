use crate::{http::HttpContext, manifest::Resolved, Result};
use async_trait::async_trait;

pub mod instagram;
pub mod reddit;
pub mod tiktok;
pub mod twitter;
pub mod web;
pub mod youtube;

#[async_trait]
pub trait Extractor: Send + Sync {
    fn name(&self) -> &'static str;
    fn can_handle(&self, url: &str) -> bool;
    /// Everything behind the link: one video, several for a multi-video post, or a whole list.
    async fn extract(&self, http: &HttpContext, url: &str) -> Result<Resolved>;
}

pub fn all() -> Vec<Box<dyn Extractor>> {
    vec![
        Box::new(youtube::YouTube),
        Box::new(instagram::Instagram),
        Box::new(twitter::Twitter),
        Box::new(tiktok::TikTok),
        Box::new(reddit::Reddit),
    ]
}

pub fn find(url: &str) -> Option<Box<dyn Extractor>> {
    all().into_iter().find(|e| e.can_handle(url))
}
