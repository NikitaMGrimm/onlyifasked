use std::path::Path;

use anyhow::Result;
use onlyifasked::config::Config;
use onlyifasked::store::Store;
use serde_json::Value;

use super::output::{
    clean_terminal, description, print_decision, print_private_reason, private_reason,
};

pub(super) fn log(dir: &Path, as_json: bool, replies: bool, limit: usize) -> Result<()> {
    let config = Config::load(dir)?;
    if !config.database.exists() {
        if !as_json {
            println!("TIME      CHANNEL      MESSAGE    OUTCOME  STAGE     REASON");
        }
        return Ok(());
    }
    let store = Store::read_only(config.database)?;
    let decisions = store.recent_decisions(limit)?;
    if as_json {
        for decision in decisions {
            let author = store
                .message(&decision.message_id)?
                .map(|message| message.author_id);
            let mut value = serde_json::to_value(&decision)?;
            if let Some(author) = author {
                value["author_id"] = Value::String(author);
            }
            value["reason_code"] = value["reason"].clone();
            value["reason"] = Value::String(description(&decision));
            if replies
                && let Some(reply) = decision.verdict.as_ref().and_then(|v| v.reply.as_deref())
            {
                value["reply"] = Value::String(clean_terminal(reply));
            }
            if replies && let Some(reason) = private_reason(&decision) {
                value["private_reason"] = Value::String(reason);
            }
            println!("{}", value);
        }
    } else {
        println!("TIME      CHANNEL      MESSAGE    OUTCOME  STAGE     REASON");
        for decision in decisions {
            let author = store
                .message(&decision.message_id)?
                .map(|message| message.author_id);
            print_decision(&decision, author.as_deref(), replies);
            if replies {
                print_private_reason(&decision);
            }
        }
    }
    Ok(())
}
