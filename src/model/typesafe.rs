use std::collections::BTreeMap;

use async_trait::async_trait;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Http;
use crate::config::{FilterConfig, Secret};
use crate::filter::{Classifier, discord_block};
use crate::ports::{PortError, PortResult};

/// System One answers typed questions directly, without generating chat text.
struct SystemOne(Http);

pub(super) fn new(
    config: &FilterConfig,
    key: Option<&Secret>,
) -> anyhow::Result<Box<dyn Classifier>> {
    let url = config
        .base_url
        .as_deref()
        .unwrap_or("https://api.typesafe.ai");
    let key = key.ok_or_else(|| anyhow::anyhow!("set filter.api_key_env"))?;
    Ok(Box::new(SystemOne(Http::endpoint(
        &config.model,
        url,
        Some("systemone"),
        Some(key),
        false,
    )?)))
}

#[async_trait]
impl Classifier for SystemOne {
    async fn probability(&self, question: &str, data: Value) -> PortResult<f64> {
        let state = discord_block(&data);
        let response: Response = self
            .0
            .post(json!({
                "model":self.0.model,
                "state":state,
                "questions":{"unanswered":{"type":"noul","instructions":question}}
            }))
            .await?;
        let Answer::Noul { noul } = response
            .answers
            .get("unanswered")
            .ok_or(PortError::Invalid)?;
        Ok(*noul)
    }
}

#[derive(Deserialize)]
struct Response {
    answers: BTreeMap<String, Answer>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
enum Answer {
    Noul { noul: f64 },
}
