//! Explicit requests live in the public, append-only comment log. Only the
//! structured actions below change their state. An inbox ack is independent.
use super::*;
use std::collections::BTreeMap;

#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum, schemars::JsonSchema,
)]
#[serde(rename_all = "snake_case")]
pub enum Exchange {
    Request,
    Answer,
    Withdraw,
}

impl Exchange {
    pub(super) fn validate(self, log: &[Comment], author: &str, meta: &CommentMeta) -> Result<()> {
        let invalid = |reason: &str| StoreError::InvalidQuery(reason.into());
        let peer = meta
            .recipient
            .as_deref()
            .ok_or_else(|| invalid("missing recipient"))?;
        validate_agent(peer)?;
        if peer == author || meta.client_message_id.is_none() {
            return Err(invalid(
                "expected a distinct recipient and client_message_id",
            ));
        }
        match self {
            Self::Request if meta.reply_to.is_none() => Ok(()),
            Self::Request => Err(invalid("a request must start its own thread")),
            Self::Answer | Self::Withdraw => {
                let id = meta
                    .reply_to
                    .ok_or_else(|| invalid("expected reply_to on the request"))?;
                let request = log
                    .iter()
                    .find(|c| c.id == id && c.meta.exchange == Some(Self::Request))
                    .ok_or_else(|| invalid("reply_to must name a peer request on this task"))?;
                if !self.matches(request, author, peer) {
                    return Err(invalid("wrong author or recipient for this request"));
                }
                if log
                    .iter()
                    .any(|c| c.meta.reply_to == Some(id) && c.meta.exchange.is_some())
                {
                    return Err(StoreError::Workflow("request already closed".into()));
                }
                Ok(())
            }
        }
    }

    fn matches(self, request: &Comment, author: &str, peer: &str) -> bool {
        let (from, to) = match self {
            Self::Answer => (peer, author),
            Self::Withdraw => (author, peer),
            Self::Request => return false,
        };
        request.author == from && request.meta.recipient.as_deref() == Some(to)
    }
}

/// One pass in append order. Keep only the current agent's open requests.
pub(super) fn open_requests<'a>(log: &'a [Comment], agent: &str) -> BTreeMap<u64, &'a Comment> {
    let mut open = BTreeMap::new();
    for c in log {
        let (Some(action), Some(peer)) = (c.meta.exchange, c.meta.recipient.as_deref()) else {
            continue;
        };
        if c.author != agent && peer != agent {
            continue;
        }
        if action == Exchange::Request {
            open.insert(c.id, c);
        } else if let Some(id) = c.meta.reply_to
            && let Some(request) = open.get(&id)
            && action.matches(request, &c.author, peer)
        {
            open.remove(&id);
        }
    }
    open
}
