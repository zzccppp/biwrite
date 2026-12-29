//! The HTTP provider shared by all three wire formats (OpenAI chat
//! completions, OpenAI Responses, Anthropic Messages).
//!
//! One exchange sends a system and a user text and streams the answer back.
//! It picks a key from the pool, records the request for the request log,
//! drops optional parameters the endpoint rejects, and moves on to another
//! key when the failure was the key's (rate limit, invalid, out of quota).
//! Translation and the writing assistant both go through it.

use std::sync::Arc;

use biwrite_engine::{
    BatchOutput, BatchPartialFn, BoxFuture, PartialFn, TokenUsage, TranslateError,
    TranslationOutput, TranslationRequest, Translator,
};
use reqwest::RequestBuilder;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use serde_json::Value;

use crate::chat::{ChatModel, ChatOutput, ChatRequest, ImageInput};
use crate::clean::{clean_output, strip_reasoning};
use crate::config::{ProviderConfig, ProviderKind, WireApi};
use crate::http::{Core, error_from_response, invalid, send};
use crate::keys::{Failover, KeyFn, KeyStatus, Lease};
use crate::observe::{Declared, RequestObserver, RequestRecord, Tap, endpoint_label};
use crate::prompt::{self, PromptSource};
use crate::squeeze::SqueezeBoard;
use crate::{anthropic, openai, responses};

/// Purpose of translation requests (part of every record).
pub const TRANSLATE: &str = "translate";
/// The purpose of a short translation that keeps a key's place at a
/// crowded relay (see [`crate::squeeze::ping`]).
pub const KEEP_ALIVE: &str = "keep-alive";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wire {
    Chat,
    Responses,
    Anthropic,
}

/// A request body and what it declares.
pub(crate) struct Body {
    pub json: Value,
    /// Optional parameters included (candidates for dropping).
    pub sent: Vec<&'static str>,
    pub declared: Declared,
}

/// Text streamed back by one request, before any cleanup.
pub(crate) struct Streamed {
    pub text: String,
    pub usage: TokenUsage,
}

/// The output was cut off by the output limit.
pub(crate) fn cut_off(purpose: &str) -> TranslateError {
    invalid(if purpose == TRANSLATE {
        "the translation was cut off (output limit reached)"
    } else {
        "the answer was cut off (output limit reached)"
    })
}

/// The provider's content filter blocked the output.
pub(crate) fn filtered(purpose: &str) -> TranslateError {
    TranslateError::Rejected {
        status: 200,
        message: if purpose == TRANSLATE {
            "the provider's content filter blocked this paragraph".into()
        } else {
            "the provider's content filter blocked this request".into()
        },
    }
}

/// The model refused to answer.
pub(crate) fn refused(purpose: &str) -> TranslateError {
    TranslateError::Rejected {
        status: 200,
        message: if purpose == TRANSLATE {
            "the model declined to translate this paragraph".into()
        } else {
            "the model declined this request".into()
        },
    }
}

pub struct HttpProvider {
    single_attempt: bool,
    core: Core,
    wire: Wire,
    endpoint: String,
}

impl HttpProvider {
    pub fn new(
        config: ProviderConfig,
        keys: KeyFn,
        prompts: Arc<dyn PromptSource>,
        observer: Arc<dyn RequestObserver>,
    ) -> Result<Self, TranslateError> {
        let wire = match (config.kind, config.wire_api) {
            (ProviderKind::Anthropic, _) => Wire::Anthropic,
            (_, WireApi::Responses) => Wire::Responses,
            _ => Wire::Chat,
        };
        let endpoint = match wire {
            Wire::Chat => format!("{}/chat/completions", config.base_url),
            Wire::Responses => format!("{}/responses", config.base_url),
            Wire::Anthropic => format!(
                "{}/v1/messages",
                crate::config::anthropic_base(&config.base_url)
            ),
        };
        Ok(Self {
            single_attempt: false,
            core: Core::new(config, keys, prompts, observer)?,
            wire,
            endpoint,
        })
    }

    pub fn single_attempt(mut self) -> Self {
        self.single_attempt = true;
        self
    }

    /// Per-key state of the pool, once the keys have been read.
    pub fn key_status(&self) -> Option<Vec<KeyStatus>> {
        self.core.keys.status()
    }

    /// The configuration it was built for.
    pub fn config(&self) -> &ProviderConfig {
        &self.core.config
    }

    /// Send requests to the keys on `board` first, and record there the
    /// keys that get through (see [`crate::squeeze`]).
    pub fn join_board(&self, board: Arc<SqueezeBoard>) {
        self.core.keys.join_board(board);
    }

    /// The keys changed: read them from `keys` before the next request.
    /// Requests in flight go on; keys that stay keep their state.
    pub fn reload_keys(&self, keys: KeyFn) {
        self.core.keys.reload(keys);
    }

    fn wanted(&self) -> &'static [(&'static str, &'static [&'static str])] {
        match self.wire {
            Wire::Chat | Wire::Responses => &[],
            Wire::Anthropic => anthropic::WANTED,
        }
    }

    fn droppable(&self) -> &'static [(&'static str, &'static [&'static str])] {
        match self.wire {
            Wire::Chat => openai::DROPPABLE,
            Wire::Responses => responses::DROPPABLE,
            Wire::Anthropic => anthropic::DROPPABLE,
        }
    }

    fn body(
        &self,
        system: &str,
        user: &str,
        images: &[ImageInput],
        purpose: &str,
        route: u64,
    ) -> Body {
        match self.wire {
            Wire::Chat => openai::body(&self.core, system, user, images),
            Wire::Responses => responses::body(&self.core, system, user, images, purpose, route),
            Wire::Anthropic => anthropic::body(&self.core, system, user, images),
        }
    }

    fn request(&self, key: &str, sent: &[&'static str]) -> RequestBuilder {
        let request = self
            .core
            .client
            .post(&self.endpoint)
            .header(ACCEPT, "text/event-stream")
            .header(CONTENT_TYPE, "application/json");
        match self.wire {
            Wire::Chat | Wire::Responses if key.is_empty() => request,
            Wire::Chat | Wire::Responses => request.bearer_auth(key),
            Wire::Anthropic => anthropic::headers(request, key, sent),
        }
    }

    async fn attempt(
        &self,
        lease: &Lease<'_>,
        body: &Body,
        purpose: &str,
        tap: &mut Tap<'_>,
        on_partial: PartialFn<'_>,
    ) -> Result<Streamed, TranslateError> {
        let key = &lease.key;
        let request = self.request(key, &body.sent).body(body.json.to_string());
        let resp = send(request, key).await?;
        tap.status(resp.status().as_u16());
        if !resp.status().is_success() {
            return Err(error_from_response(resp, key).await);
        }
        match self.wire {
            Wire::Chat => openai::read_stream(resp, key, purpose, tap, on_partial).await,
            Wire::Responses => responses::read_stream(resp, key, purpose, tap, on_partial).await,
            Wire::Anthropic => anthropic::read_stream(resp, key, purpose, tap, on_partial).await,
        }
    }

    /// Send one prompt and stream the answer, rotating keys and dropping
    /// rejected optional parameters as needed.
    pub(crate) async fn exchange(
        &self,
        purpose: &str,
        system: &str,
        user: &str,
        images: &[ImageInput],
        on_partial: PartialFn<'_>,
    ) -> Result<Streamed, TranslateError> {
        let droppable = self.droppable();
        let wanted = self.wanted();
        let mut param_retries = 0;
        let mut feature_retries = 0;
        let mut key_retries = 0;
        let mut transient_retries = 0;
        loop {
            let lease = self.core.keys.acquire().await?;
            let body = self.body(system, user, images, purpose, lease.route);
            let mut tap = Tap::start(
                &self.core.observer,
                &lease.key,
                RequestRecord {
                    purpose: purpose.to_owned(),
                    provider: self.core.config.name.clone(),
                    wire: self.core.config.wire_label().to_owned(),
                    endpoint: endpoint_label(&self.endpoint),
                    key: Some(lease.key_use()),
                    request: body.declared.clone(),
                    prompt_chars: system.chars().count() + user.chars().count(),
                    system: system.to_owned(),
                    user: user.to_owned(),
                    notes: if images.is_empty() {
                        Vec::new()
                    } else {
                        vec![format!("{} image(s) attached", images.len())]
                    },
                    ..Default::default()
                },
            );
            let result = self
                .attempt(&lease, &body, purpose, &mut tap, on_partial)
                .await;
            let err = match result {
                Ok(streamed) => {
                    tap.output(&streamed.text);
                    tap.finish(&Ok::<(), TranslateError>(()), streamed.text.chars().count());
                    self.core.keys.succeeded(&lease);
                    return Ok(streamed);
                }
                Err(err) => err,
            };
            if self.single_attempt {
                return Err(err);
            }
            if param_retries < droppable.len()
                && let Some(param) = self.core.retry_without(&err, droppable, &body.sent)
            {
                param_retries += 1;
                tap.note(format!(
                    "the endpoint rejected `{param}`: retrying without it"
                ));
                tap.finish(&Err::<(), _>(err), 0);
                on_partial("");
                continue;
            }
            if feature_retries < wanted.len()
                && let Some(feature) = self.core.retry_with(&err, wanted, &body.sent)
            {
                feature_retries += 1;
                tap.note(format!(
                    "the endpoint asked for `{feature}`, so the request goes again with it"
                ));
                tap.finish(&Err::<(), _>(err), 0);
                on_partial("");
                continue;
            }
            // A server or network failure is most likely not the key's:
            // one other key is tried, then the queue backs off and retries.
            let transient = matches!(
                err,
                TranslateError::Server { .. } | TranslateError::Network(_)
            );
            let failover = self.core.keys.report(&lease, &err);
            let again = match failover {
                Failover::No => false,
                Failover::Now | Failover::Again => {
                    key_retries + 1 < lease.count && !(transient && transient_retries > 0)
                }
                // Keys were added meanwhile (once per reload).
                Failover::KeysChanged => !(transient && transient_retries > 0),
            };
            if again {
                key_retries += 1;
                transient_retries += usize::from(transient);
                tap.note(if failover == Failover::Again {
                    format!(
                        "key {} of {} got through to the crowded relay: asking it again",
                        lease.index + 1,
                        lease.count
                    )
                } else {
                    format!(
                        "key {} of {} set aside: retrying with another key",
                        lease.index + 1,
                        lease.count
                    )
                });
                tap.finish(&Err::<(), _>(err), 0);
                on_partial("");
                continue;
            }
            tap.finish(&Err::<(), _>(err.clone()), 0);
            return Err(err);
        }
    }

    async fn translate_one(
        &self,
        req: &TranslationRequest,
        on_partial: PartialFn<'_>,
    ) -> Result<TranslationOutput, TranslateError> {
        let messages = prompt::build(req, self.core.prompts.system_prompt(req.direction));
        let out = self
            .exchange(TRANSLATE, &messages.system, &messages.user, &[], on_partial)
            .await?;
        let cleaned = clean_output(&out.text, &req.source);
        if cleaned.is_empty() {
            return Err(invalid("the model returned no translation"));
        }
        Ok(TranslationOutput {
            text: cleaned,
            usage: out.usage,
        })
    }

    /// Send one short translation, its words, wording and system prompt
    /// drawn anew (see `crate::probe`), to keep a key's place or to try it.
    /// Reported as `purpose`.
    pub(crate) async fn probe(&self, purpose: &str) -> Result<(), TranslateError> {
        let (system, user) = crate::probe::prompt();
        self.exchange(purpose, &system, &user, &[], &|_| {})
            .await
            .map(|_| ())
    }

    async fn translate_many(
        &self,
        reqs: &[TranslationRequest],
        on_partial: BatchPartialFn<'_>,
    ) -> Result<BatchOutput, TranslateError> {
        let Some(first) = reqs.first() else {
            return Ok(BatchOutput {
                texts: Vec::new(),
                usage: TokenUsage::default(),
            });
        };
        let messages = prompt::build_batch(reqs, self.core.prompts.system_prompt(first.direction));
        // Each block of the streamed answer goes to its own segment. An
        // empty answer starts it again (another key): every segment's
        // partial output is cleared.
        let show = |visible: &str| {
            if visible.is_empty() {
                (0..reqs.len()).for_each(|i| on_partial(i, ""));
                return;
            }
            for b in prompt::batch_blocks(visible) {
                if let Some(i) = b.n.checked_sub(1).filter(|&i| i < reqs.len()) {
                    on_partial(i, &b.text);
                }
            }
        };
        let out = self
            .exchange(TRANSLATE, &messages.system, &messages.user, &[], &show)
            .await?;
        // Reasoning may mention blocks of its own: only the answer counts.
        let texts = prompt::parse_batch(strip_reasoning(&out.text, &messages.user), reqs.len())
            .into_iter()
            .zip(reqs)
            .map(|(text, req)| {
                text.map(|t| clean_output(&t, &req.source))
                    .filter(|t| !t.is_empty())
            })
            .collect();
        Ok(BatchOutput {
            texts,
            usage: out.usage,
        })
    }

    async fn complete_one(
        &self,
        req: &ChatRequest,
        on_partial: PartialFn<'_>,
    ) -> Result<ChatOutput, TranslateError> {
        let out = self
            .exchange(
                &req.purpose,
                &req.system,
                &req.user,
                &req.images,
                on_partial,
            )
            .await?;
        let text = strip_reasoning(&out.text, &req.user).trim().to_owned();
        if text.is_empty() {
            return Err(invalid("the model returned an empty answer"));
        }
        Ok(ChatOutput {
            text,
            usage: out.usage,
        })
    }
}

impl Translator for HttpProvider {
    fn provider(&self) -> &str {
        &self.core.identity
    }

    fn model(&self) -> &str {
        &self.core.config.model
    }

    fn max_retries(&self) -> Option<u32> {
        self.core.config.max_retries
    }

    fn translate<'a>(
        &'a self,
        request: &'a TranslationRequest,
        on_partial: PartialFn<'a>,
    ) -> BoxFuture<'a, Result<TranslationOutput, TranslateError>> {
        Box::pin(self.translate_one(request, on_partial))
    }

    fn translate_batch<'a>(
        &'a self,
        requests: &'a [TranslationRequest],
        on_partial: BatchPartialFn<'a>,
    ) -> BoxFuture<'a, Result<BatchOutput, TranslateError>> {
        Box::pin(self.translate_many(requests, on_partial))
    }
}

impl ChatModel for HttpProvider {
    fn label(&self) -> String {
        format!("{} · {}", self.core.config.name, self.core.config.model)
    }

    fn complete<'a>(
        &'a self,
        request: &'a ChatRequest,
        on_partial: PartialFn<'a>,
    ) -> BoxFuture<'a, Result<ChatOutput, TranslateError>> {
        Box::pin(self.complete_one(request, on_partial))
    }

    fn max_retries(&self) -> Option<u32> {
        self.core.config.max_retries
    }
}

#[cfg(test)]
mod preset_tests {
    use super::*;

    #[tokio::test]
    async fn chat_endpoints_keep_the_entire_base_path() {
        let expected = [
            "https://generativelanguage.googleapis.com/v1beta/openai/chat/completions",
            "https://api.x.ai/v1/chat/completions",
            "https://api.mistral.ai/v1/chat/completions",
            "https://open.bigmodel.cn/api/paas/v4/chat/completions",
            "https://api.z.ai/api/paas/v4/chat/completions",
            "https://ark.cn-beijing.volces.com/api/v3/chat/completions",
            "https://api.minimaxi.com/v1/chat/completions",
            "https://api.minimax.io/v1/chat/completions",
            "https://api.hunyuan.cloud.tencent.com/v1/chat/completions",
            "https://qianfan.baidubce.com/v2/chat/completions",
            "https://api.stepfun.com/v1/chat/completions",
            "https://dashscope-intl.aliyuncs.com/compatible-mode/v1/chat/completions",
            "https://api.moonshot.ai/v1/chat/completions",
            "https://api.siliconflow.cn/v1/chat/completions",
            "https://api-inference.modelscope.cn/v1/chat/completions",
            "https://api.groq.com/openai/v1/chat/completions",
            "https://api.together.xyz/v1/chat/completions",
            "https://api.fireworks.ai/inference/v1/chat/completions",
            "https://api.cerebras.ai/v1/chat/completions",
            "http://localhost:1234/v1/chat/completions",
            "http://localhost:8000/v1/chat/completions",
        ];
        let presets = crate::presets();
        assert_eq!(presets.len(), 11 + expected.len());
        for (preset, endpoint) in presets[11..].iter().zip(expected) {
            assert!(preset.model.is_empty());
            let config = ProviderConfig {
                kind: preset.kind,
                wire_api: preset.wire_api,
                base_url: preset.base_url.into(),
                ..Default::default()
            };
            let provider = HttpProvider::new(
                config,
                Arc::new(|| Ok(vec![])),
                Arc::new(crate::DefaultPrompts),
                Arc::new(crate::NoObserver),
            )
            .unwrap();
            assert_eq!(provider.endpoint, endpoint);
            if preset.group == "local" {
                let lease = provider.core.keys.acquire().await.unwrap();
                let request = provider.request(&lease.key, &[]).build().unwrap();
                assert!(!request.headers().contains_key("authorization"));
            } else {
                assert!(provider.core.keys.acquire().await.is_err());
            }
        }
    }
}
