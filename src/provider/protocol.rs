use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncWrite, AsyncWriteExt};

use crate::domain::usage::{LimitWindow, RemainingPercent, UsageSnapshot, WindowKind};
use crate::provider::app_server::ProviderError;

const MAX_FRAME: usize = 1024 * 1024;

#[derive(PartialEq, Eq)]
pub(super) struct Account {
    email: Option<String>,
    plan: Option<String>,
    workspace: Option<String>,
}

impl Account {
    pub(super) fn can_retain(&self, previous: Option<&Self>) -> bool {
        self.identifiable() && previous == Some(self)
    }

    /// Optional routing/plan fields can disappear temporarily with a legacy CLI.
    /// Their absence invalidates editing but is not evidence that an account changed.
    pub(super) fn confirms_change(&self, before: &Self) -> bool {
        fn differs(a: Option<&str>, b: Option<&str>) -> bool {
            a.zip(b).is_some_and(|(a, b)| a != b)
        }
        differs(self.email.as_deref(), before.email.as_deref())
            || differs(self.workspace.as_deref(), before.workspace.as_deref())
            || differs(self.display_plan(), before.display_plan())
    }

    pub(super) fn identifiable(&self) -> bool {
        self.email.is_some()
    }

    pub(super) fn check_workspace(&self, limits: &Value) -> Result<(), ProviderError> {
        let reported = limits
            .get("accountId")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty());
        match (self.workspace.as_deref(), reported) {
            (Some(expected), Some(actual)) if expected != actual => {
                Err(ProviderError::AccountChanged)
            }
            _ => Ok(()), // Older CLIs may not supply one or both IDs.
        }
    }

    #[cfg(windows)]
    pub(super) fn history_scope(&self, limits: &Value, key: &[u8; 32]) -> Option<String> {
        let email = self.email.as_deref()?;
        let workspace = self.workspace.as_deref()?;
        if limits.get("accountId")?.as_str()? != workspace {
            return None;
        }
        crate::identity::history_scope(key, workspace, email)
    }

    /// A persisted manual date requires agreement between two official replies.
    /// Older CLIs may still display the plan without binding any billing metadata.
    pub(super) fn subscription_scope(&self, limits: &Value) -> Option<crate::subscription::Scope> {
        let workspace = self.workspace.as_deref()?;
        if limits.get("accountId")?.as_str()? != workspace {
            return None;
        }
        crate::subscription::Scope::from_identity(workspace, self.email.as_deref()?)
    }

    pub(super) fn display_plan(&self) -> Option<&'static str> {
        match self.plan.as_deref()? {
            "free" => Some("ChatGPT Free"),
            "go" => Some("ChatGPT Go"),
            "plus" => Some("ChatGPT Plus"),
            "pro" => Some("ChatGPT Pro"),
            "team" => Some("ChatGPT Team"),
            "business" => Some("ChatGPT Business"),
            "enterprise" => Some("ChatGPT Enterprise"),
            "edu" => Some("ChatGPT Edu"),
            _ => None,
        }
    }
}

pub(super) fn account(result: &Value) -> Result<Account, ProviderError> {
    let account = result.get("account").ok_or(ProviderError::InvalidMessage)?;
    if account.is_null() {
        return Err(ProviderError::Unauthorized);
    }
    match account.get("type").and_then(Value::as_str) {
        Some("chatgpt") => Ok(Account {
            email: account
                .get("email")
                .and_then(Value::as_str)
                .filter(|email| !email.is_empty())
                .map(str::to_owned),
            plan: account
                .get("planType")
                .and_then(Value::as_str)
                .map(str::to_owned),
            workspace: result
                .get("workspaceRouting")
                .and_then(|routing| routing.get("chatgptAccountId"))
                .and_then(Value::as_str)
                .filter(|workspace| !workspace.is_empty())
                .map(str::to_owned),
        }),
        Some(_) => Err(ProviderError::UnsupportedAccount),
        None => Err(ProviderError::InvalidMessage),
    }
}

pub(super) fn normalize(result: &Value, now: SystemTime) -> Result<UsageSnapshot, ProviderError> {
    let legacy = result
        .get("rateLimits")
        .ok_or(ProviderError::InvalidMessage)?;
    if !legacy.is_object() {
        return Err(ProviderError::InvalidMessage);
    }
    let bucket = match result.get("rateLimitsByLimitId") {
        Some(Value::Object(buckets)) => buckets.get("codex"),
        None | Some(Value::Null) => match legacy.get("limitId") {
            None | Some(Value::Null) => Some(legacy),
            Some(id) if id == "codex" => Some(legacy),
            _ => None,
        },
        _ => return Err(ProviderError::InvalidMessage),
    };
    let window = |kind: WindowKind| -> Option<LimitWindow> {
        let bucket = bucket?;
        let mut matches = ["primary", "secondary"].into_iter().filter_map(|key| {
            let entry = bucket.get(key)?;
            (entry.get("windowDurationMins")?.as_u64()? == kind.duration().as_secs() / 60)
                .then_some(entry)
        });
        let entry = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        let used = u8::try_from(entry.get("usedPercent")?.as_u64()?).ok()?;
        let remaining = RemainingPercent::new(f64::from(100_u8.checked_sub(used)?))?;
        let reset_at_utc = entry
            .get("resetsAt")
            .and_then(Value::as_u64)
            .and_then(|seconds| UNIX_EPOCH.checked_add(Duration::from_secs(seconds)));
        Some(LimitWindow {
            remaining,
            reset_at_utc,
        })
    };

    Ok(UsageSnapshot {
        short: window(WindowKind::FiveHours),
        long: window(WindowKind::SevenDays),
        observed_at_utc: now,
        source: "codex-app-server",
        account_scope: None,
    })
}

pub(super) struct Wire<R, W> {
    reader: R,
    writer: W,
    frame: Vec<u8>,
    next_id: u64,
}

impl<R: AsyncBufRead + Unpin, W: AsyncWrite + Unpin> Wire<R, W> {
    pub(super) fn new(reader: R, writer: W) -> Self {
        Self {
            reader,
            writer,
            frame: Vec::new(),
            next_id: 1,
        }
    }

    async fn send(&mut self, message: Value) -> Result<(), ProviderError> {
        let mut line = serde_json::to_vec(&message).map_err(|_| ProviderError::InvalidMessage)?;
        line.push(b'\n');
        self.writer
            .write_all(&line)
            .await
            .map_err(|_| ProviderError::Transport)?;
        self.writer
            .flush()
            .await
            .map_err(|_| ProviderError::Transport)
    }

    pub(super) async fn receive(&mut self) -> Result<Value, ProviderError> {
        loop {
            let chunk = self
                .reader
                .fill_buf()
                .await
                .map_err(|_| ProviderError::Transport)?;
            if chunk.is_empty() {
                return Err(if self.frame.is_empty() {
                    ProviderError::EndOfStream
                } else {
                    ProviderError::InvalidMessage
                });
            }
            let newline = chunk.iter().position(|&byte| byte == b'\n');
            let length = newline.map_or(chunk.len(), |end| end + 1);
            if self.frame.len() + length > MAX_FRAME {
                return Err(ProviderError::FrameTooLarge);
            }
            // Keep the partial frame across cancellation when the idle read loses a select race.
            self.frame.extend_from_slice(&chunk[..length]);
            self.reader.consume(length);
            if newline.is_some() {
                let parsed =
                    serde_json::from_slice(&self.frame).map_err(|_| ProviderError::InvalidMessage);
                self.frame.clear();
                return parsed.and_then(|value: Value| {
                    value
                        .is_object()
                        .then_some(value)
                        .ok_or(ProviderError::InvalidMessage)
                });
            }
        }
    }

    pub(super) async fn request(
        &mut self,
        method: &str,
        params: Option<Value>,
    ) -> Result<Value, ProviderError> {
        let id = self.next_id;
        self.next_id += 1;
        let mut request = json!({"method": method, "id": id});
        if let Some(params) = params {
            request["params"] = params;
        }
        self.send(request).await?;
        loop {
            let mut response = self.receive().await?;
            if account_changed(&response) {
                return Err(ProviderError::AccountChanged);
            }
            if response.get("method").is_some()
                || response.get("id").and_then(Value::as_u64) != Some(id)
            {
                continue;
            }
            self.check_queued_account_updates().await?;
            return match (response.get("result").is_some(), response.get("error")) {
                (true, None) => Ok(response["result"].take()),
                (false, Some(error)) => match error.get("code").and_then(Value::as_i64) {
                    Some(-32601) => Err(ProviderError::Unsupported),
                    Some(code) => Err(ProviderError::Server(code)),
                    None => Err(ProviderError::InvalidMessage),
                },
                _ => Err(ProviderError::InvalidMessage),
            };
        }
    }

    async fn check_queued_account_updates(&mut self) -> Result<(), ProviderError> {
        // A notification queued behind the reply can invalidate it before publication.
        loop {
            tokio::select! {
                biased;
                message = self.receive() => match message {
                    Ok(message) if account_changed(&message) => return Err(ProviderError::AccountChanged),
                    Ok(_) => {},
                    Err(ProviderError::EndOfStream) => return Ok(()),
                    Err(error) => return Err(error),
                },
                _ = std::future::ready(()) => return Ok(()),
            }
        }
    }

    pub(super) async fn initialize(&mut self) -> Result<(), ProviderError> {
        let initialized = self
            .request(
                "initialize",
                Some(json!({
                    "clientInfo": {
                        "name": "codex_usage_monitor",
                        "title": "Codex Usage Monitor",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                })),
            )
            .await?;
        if !initialized.is_object() {
            return Err(ProviderError::InvalidMessage);
        }
        self.send(json!({"method": "initialized"})).await
    }
}

pub(super) fn notification(message: &Value) -> Option<&str> {
    if message.get("id").is_some() {
        return None;
    }
    message.get("method")?.as_str()
}

pub(super) fn account_changed(message: &Value) -> bool {
    let params = &message["params"];
    notification(message) == Some("account/updated")
        && !(params["reason"].as_str() == Some("workspaceRoutingReady")
            && params.get("authMode").is_none_or(|mode| mode == "chatgpt"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn history_scope_requires_matching_workspace_and_separates_users() {
        let scope = |email, workspace, limit_workspace| {
            let account = account(&json!({
                "account": {"type": "chatgpt", "email": email, "planType": "plus"},
                "workspaceRouting": {"chatgptAccountId": workspace},
            }))
            .unwrap();
            account.history_scope(&json!({"accountId": limit_workspace}), &[13; 32])
        };
        let first = scope("first@example.invalid", "one", "one").unwrap();
        assert_eq!(
            scope("first@example.invalid", "one", "one"),
            Some(first.clone())
        );
        assert_ne!(
            scope("second@example.invalid", "one", "one"),
            Some(first.clone())
        );
        assert_ne!(scope("first@example.invalid", "two", "two"), Some(first));
        assert_eq!(scope("first@example.invalid", "one", "two"), None);
        assert_eq!(scope("first@example.invalid", "", ""), None);
    }
    #[test]
    fn rejects_only_explicit_account_mismatch() {
        for (workspace, reported, expected) in [
            (Some("A"), Some("B"), Err(ProviderError::AccountChanged)),
            (Some("A"), Some("A"), Ok(())),
            (None, Some("B"), Ok(())),
            (Some("A"), None, Ok(())),
            (Some("A"), Some(""), Ok(())),
        ] {
            let account = account(&json!({"account":{"type":"chatgpt"}, "workspaceRouting":{"chatgptAccountId":workspace}})).unwrap();
            assert_eq!(
                account.check_workspace(&json!({"accountId":reported})),
                expected
            );
        }
    }
    use tokio::io::{BufReader, duplex, sink};

    #[test]
    fn recognizes_signed_out_and_unsupported_accounts() {
        for (input, error) in [
            (json!({"account": null}), ProviderError::Unauthorized),
            (
                json!({"account": {"type": "apiKey"}}),
                ProviderError::UnsupportedAccount,
            ),
            (json!({"account": {}}), ProviderError::InvalidMessage),
        ] {
            assert!(matches!(account(&input), Err(actual) if actual == error));
        }
    }

    #[test]
    fn selects_codex_by_bucket_and_window_duration() {
        let input = json!({
            "rateLimits": {"limitId": "other", "primary": {"windowDurationMins": 300, "usedPercent": 99}},
            "rateLimitsByLimitId": {"codex": {
                "primary": {"windowDurationMins": 10080, "usedPercent": 60, "resetsAt": 1700000000},
                "secondary": {"windowDurationMins": 300, "usedPercent": 12, "resetsAt": null},
                "unknownField": "ignored"
            }}
        });
        let result = normalize(&input, UNIX_EPOCH).unwrap();
        assert_eq!(result.short.unwrap().remaining.to_string(), "88%");
        assert_eq!(result.long.unwrap().remaining.to_string(), "40%");
        assert_eq!(result.short.unwrap().reset_at_utc, None);
        assert_eq!(
            result.long.unwrap().reset_at_utc,
            Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000))
        );
        assert!(result.account_scope.is_none());
    }

    #[test]
    fn unknown_or_invalid_windows_do_not_hide_the_other_window() {
        let mut input = json!({"rateLimits": {
            "primary": {"windowDurationMins": 300, "usedPercent": 101},
            "secondary": {"windowDurationMins": 10080, "usedPercent": 0}
        }});
        let result = normalize(&input, UNIX_EPOCH).unwrap();
        assert!(result.short.is_none());
        assert_eq!(result.long.unwrap().remaining.to_string(), "100%");
        input["rateLimits"]["primary"]["windowDurationMins"] = json!(10080);
        assert!(normalize(&input, UNIX_EPOCH).unwrap().long.is_none());

        input["rateLimitsByLimitId"] = json!({"different": input["rateLimits"].clone()});
        let result = normalize(&input, UNIX_EPOCH).unwrap();
        assert!(result.short.is_none() && result.long.is_none());
    }

    #[tokio::test]
    async fn correlates_response_ids_and_discards_error_text() {
        let input = concat!(
            r#"{"id":99,"result":{"ignored":true}}"#,
            "\n",
            r#"{"method":"account/rateLimits/updated","params":{}}"#,
            "\n",
            r#"{"id":1,"result":{"matched":true}}"#,
            "\r\n",
        );
        let mut wire = Wire::new(BufReader::new(input.as_bytes()), sink());
        assert_eq!(
            wire.request("example", None).await,
            Ok(json!({"matched": true}))
        );
        assert_eq!(wire.receive().await, Err(ProviderError::EndOfStream));

        for (code, expected) in [
            (-32603, ProviderError::Server(-32603)),
            (-32601, ProviderError::Unsupported),
        ] {
            let error = format!(
                "{}\n",
                json!({"id": 1, "error": {
                    "code": code, "message": "redacted fixture text"
                }})
            );
            let mut wire = Wire::new(BufReader::new(error.as_bytes()), sink());
            assert_eq!(wire.request("example", None).await, Err(expected));
        }
    }

    #[tokio::test]
    async fn account_updates_are_checked_on_both_sides_of_the_correlated_reply() {
        for (params, changes_account) in [
            (json!({"authMode": "chatgpt", "planType": "plus"}), true),
            (json!({"authMode": "chatgpt", "reason": null}), true),
            (
                json!({"authMode": null, "planType": null, "reason": null}),
                true,
            ),
            (
                json!({"authMode": "chatgpt", "reason": "futureReason"}),
                true,
            ),
            (json!({"authMode": "chatgpt", "reason": 42}), true),
            (
                json!({"authMode": null, "reason": "workspaceRoutingReady"}),
                true,
            ),
            (json!({"reason": "workspaceRoutingReady"}), false),
            (
                json!({"authMode": "chatgpt", "planType": "plus", "reason": "workspaceRoutingReady"}),
                false,
            ),
        ] {
            let update = json!({"method": "account/updated", "params": params});
            let result = json!({"rateLimits": {}});
            let reply = json!({"id": 1, "result": result});
            for frames in [[&update, &reply], [&reply, &update]] {
                let input = format!("{}\n{}\n", frames[0], frames[1]);
                let mut wire = Wire::new(BufReader::new(input.as_bytes()), sink());
                let actual = wire.request("account/rateLimits/read", None).await;
                if changes_account {
                    assert_eq!(actual, Err(ProviderError::AccountChanged), "{input}");
                } else {
                    assert_eq!(actual, Ok(result.clone()), "{input}");
                }
            }
        }
    }

    #[tokio::test]
    async fn rejects_invalid_truncated_and_oversize_frames() {
        let large = vec![b'a'; MAX_FRAME + 1];
        for (bytes, error) in [
            (&b"[]\n"[..], ProviderError::InvalidMessage),
            (&b"{bad}\n"[..], ProviderError::InvalidMessage),
            (&b"{\"unfinished\":"[..], ProviderError::InvalidMessage),
            (&large[..], ProviderError::FrameTooLarge),
        ] {
            let mut wire = Wire::new(BufReader::new(bytes), sink());
            assert_eq!(wire.receive().await, Err(error));
        }
    }

    #[tokio::test]
    async fn idle_read_cancellation_preserves_the_partial_frame() {
        let (mut writer, reader) = duplex(64);
        let mut wire = Wire::new(BufReader::new(reader), sink());
        writer.write_all(b"{\"part\":").await.unwrap();
        tokio::select! {
            biased;
            _ = wire.receive() => panic!("partial line completed"),
            _ = std::future::ready(()) => {}
        }
        writer.write_all(b"true}\n").await.unwrap();
        assert_eq!(wire.receive().await.unwrap(), json!({"part": true}));
    }
}
