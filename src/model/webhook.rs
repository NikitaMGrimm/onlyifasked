use async_trait::async_trait;
use serde_json::Value;

use super::Http;
use crate::config::{FilterConfig, Secret};
use crate::filter::{Classifier, Score};
use crate::ports::PortResult;

struct Webhook(Http);

pub(super) fn new(
    config: &FilterConfig,
    key: Option<&Secret>,
) -> anyhow::Result<Box<dyn Classifier>> {
    let url = config
        .base_url
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("set filter.base_url"))?;
    Ok(Box::new(Webhook(Http::endpoint(
        "", url, None, key, false,
    )?)))
}

#[async_trait]
impl Classifier for Webhook {
    async fn probability(&self, question: &str, mut data: Value) -> PortResult<f64> {
        data["question"] = question.into();
        let result: Score = self.0.post(data).await?;
        Ok(result.score)
    }
}
