//! Sending mail to NightMail addresses and the «Sent» folder, behind the Tauri commands. `mail::send::Outbox` does
//! the work; here the session gives it our keys and the registry, and the results become views for the UI.
//!
//! - `send_mail` answers an error (fixed code, [`SendError`]) only when nothing was stored or sent. Once stored, a
//!   refused delivery is the message's state (`failed` and its reason), to retry with `retry_sent`.
//! - Views carry the addresses, subject and body only to the UI; their `Debug` shows none of it.

use serde::{Deserialize, Serialize};
use ts_rs::TS;
use zeroize::{Zeroize, Zeroizing};

use super::{AppError, CoreError, MAX_BULK_IDS, MAX_PAGE, Result, Secret, Session, check_len};
use crate::mail::directory::{DirectoryError, Recipient};
use crate::mail::e2e::{MAX_MAIL_LENGTH, MAX_SUBJECT_LENGTH};
use crate::mail::send::{OutboxError, SendContext, SendError};
use crate::orchestrator::{sync_target, tracked};
use crate::store::{Address, Delivery, SendFailure, SentFilter, SentRecipient, SentState, SentSummary};

/// Longest recipient text accepted from the UI, for each one: an address takes at most 255 bytes, plus spaces around
/// it.
const MAX_RECIPIENT_TEXT: usize = 512;

/// Delivery state of a sent message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum SentStatusView {
    /// Saved, not yet confirmed by the server (in flight, or left so by an app that closed: retry it).
    Queued,
    /// The server took it. Nothing more is known: it went to a public mailbox.
    Sent,
    /// Not delivered: see `failure`. It can be retried.
    Failed,
    /// It is in the private boxes the recipient reads.
    Boxed,
    /// The recipient's app confirmed that it has it. Not that anybody read it.
    Received,
    /// Its time in the boxes is over without the confirmation the recipient's app sends.
    Undelivered,
    /// Its time in the boxes is over and whether it was received cannot be known.
    Unconfirmed,
}

/// Why a delivery failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub enum SentFailureView {
    /// The address is not (or no longer) in the registry.
    NoRecipient,
    /// The recipient's keys cannot receive mail.
    RecipientKey,
    /// The recipient's mailbox is full.
    MailboxFull,
    /// Too many messages sent: wait until `retryAt`.
    RateLimited,
    /// Over the size the server accepts.
    TooLarge,
    /// The server could not be reached or did not answer in full.
    Network,
    /// The registry could not be read to check the recipient (here or on the server).
    ChainUnavailable,
    /// Anything else.
    Failed,
    /// The server asks for a send stamp and this delivery had none: the day's quota of sends is spent (or no stamp
    /// could be made). Wait until `retryAt`.
    DailyLimit,
    /// The mail server does not hand out the recipient's key, although the address exists: the mail was not sent.
    KeyUnavailable,
    /// The key the mail server hands out for the recipient is not the one the registry names: the mail was not sent.
    KeyMismatch,
    /// It could not be delivered now (the server cannot keep it at the moment), after being tried again by itself.
    CannotStore,
}

impl From<SendFailure> for SentFailureView {
    fn from(failure: SendFailure) -> Self {
        match failure {
            SendFailure::NoRecipient => Self::NoRecipient,
            SendFailure::RecipientKey => Self::RecipientKey,
            SendFailure::MailboxFull => Self::MailboxFull,
            SendFailure::RateLimited => Self::RateLimited,
            SendFailure::TooLarge => Self::TooLarge,
            SendFailure::Network => Self::Network,
            SendFailure::ChainUnavailable => Self::ChainUnavailable,
            SendFailure::Failed => Self::Failed,
            SendFailure::DailyLimit => Self::DailyLimit,
            SendFailure::KeyUnavailable => Self::KeyUnavailable,
            SendFailure::KeyMismatch => Self::KeyMismatch,
            SendFailure::CannotStore => Self::CannotStore,
        }
    }
}

/// A sent message in the list (no body).
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SentView {
    #[ts(type = "number")]
    pub id: i64,
    /// The address it was sent from (`addrKey` in hex, as in `AddressView`).
    pub addr_key: String,
    pub from: String,
    /// Its recipients in the order written, each with its own delivery (one for a message to one).
    pub to: Vec<SentRecipientView>,
    pub subject: String,
    /// The date written in the mail (Unix seconds): the server's time when it was first sent.
    #[ts(type = "number")]
    pub sent_at: i64,
    pub status: SentStatusView,
    /// Set exactly when `status` is `failed`.
    pub failure: Option<SentFailureView>,
    /// While the server asked to wait (`rateLimited`, `chainUnavailable`): Unix seconds before which a retry does not
    /// go out. Kept only while the app is unlocked.
    #[ts(type = "number | null")]
    pub retry_at: Option<i64>,
    /// Nothing is wrong, some recipient waits for its turn to go (`mail::send::paced`),
    /// and will without anybody retrying.
    pub waiting_turn: bool,
    /// Of those waiting, one does because the server does not take it now (`mail::send::held`). It goes by itself.
    pub waiting_server: bool,
}

/// One recipient of a sent message and how its delivery went.
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SentRecipientView {
    pub address: String,
    pub status: SentStatusView,
    /// Set exactly when `status` is `failed`.
    pub failure: Option<SentFailureView>,
    /// While it waits for its moment (sent a little after the first): Unix seconds when it goes.
    #[ts(type = "number | null")]
    pub due_at: Option<i64>,
}

/// Leaves the address out of logs.
impl std::fmt::Debug for SentRecipientView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SentRecipientView").field("status", &self.status).field("failure", &self.failure).finish()
    }
}

impl SentStatusView {
    /// A mail to several shows the state of the recipient that is furthest from having it.
    fn rank(self) -> u8 {
        match self {
            Self::Queued => 0,
            Self::Failed => 1,
            Self::Undelivered => 2,
            Self::Unconfirmed => 3,
            Self::Sent => 4,
            Self::Boxed => 5,
            Self::Received => 6,
        }
    }
}

fn state_view(state: SentState) -> (SentStatusView, Option<SentFailureView>) {
    match state {
        SentState::Queued => (SentStatusView::Queued, None),
        SentState::Sent => (SentStatusView::Sent, None),
        SentState::Failed(reason) => (SentStatusView::Failed, Some(reason.into())),
    }
}

impl From<&SentRecipient> for SentRecipientView {
    fn from(r: &SentRecipient) -> Self {
        let (status, failure) = match (state_view(r.state), r.delivery) {
            // Whatever the server answered (its answer may have been lost).
            (_, Delivery::Received) => (SentStatusView::Received, None),
            ((SentStatusView::Sent, _), Delivery::Boxed) => (SentStatusView::Boxed, None),
            ((SentStatusView::Sent, _), Delivery::Undelivered) => (SentStatusView::Undelivered, None),
            ((SentStatusView::Sent, _), Delivery::Unconfirmed) => (SentStatusView::Unconfirmed, None),
            (view, _) => view,
        };
        Self { address: r.address.clone(), status, failure, due_at: r.due_at }
    }
}

/// A conversation (`get_thread`): its received messages (deleted ones left out) and the ones we sent, each oldest
/// first. The app puts them in one line by time.
#[derive(Clone, PartialEq, Eq, Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct ThreadView {
    pub received: Vec<crate::app::views::MessageView>,
    pub sent: Vec<SentView>,
}

impl std::fmt::Debug for ThreadView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ThreadView {{ received: {}, sent: {} }}", self.received.len(), self.sent.len())
    }
}

impl SentView {
    /// `recipients` as the store keeps them (`LocalStore::sent_recipients`); none stands for its first one alone.
    fn new(summary: &SentSummary, recipients: &[SentRecipient], retry_at: Option<i64>) -> Self {
        let to: Vec<SentRecipientView> = match recipients {
            [] => {
                let (status, failure) = state_view(summary.state);
                vec![SentRecipientView { address: summary.to_addr.clone(), status, failure, due_at: None }]
            }
            list => list.iter().map(SentRecipientView::from).collect(),
        };
        // As `store::sent::settle` adds them up, with what is known since the server took it. The message's own column
        // cannot say `daily-limit`: the first failed recipient's does.
        let worst = to.iter().min_by_key(|r| r.status.rank());
        let (status, failure) = worst.map_or_else(|| state_view(summary.state), |r| (r.status, r.failure));
        Self {
            id: summary.id,
            addr_key: hex::encode(summary.addr_key),
            from: summary.from_addr.clone(),
            to,
            subject: summary.subject.clone(),
            sent_at: summary.sent_at,
            status,
            failure,
            retry_at,
            waiting_turn: false,
            waiting_server: false,
        }
    }

    /// With whether the mail goes by turns now, and whether the server does not take this one.
    fn paced(mut self, paced: bool, held: bool) -> Self {
        self.waiting_turn = paced && self.to.iter().any(|r| r.due_at.is_some());
        self.waiting_server = self.waiting_turn && held;
        self
    }
}

/// Leaves the addresses and the subject out of logs.
impl std::fmt::Debug for SentView {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SentView")
            .field("id", &self.id)
            .field("status", &self.status)
            .field("failure", &self.failure)
            .finish_non_exhaustive()
    }
}

/// A sent message with its body. This copy of the body is wiped on drop (the one in the IPC response is not).
#[derive(Serialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SentDetail {
    pub summary: SentView,
    pub body: String,
}

impl Drop for SentDetail {
    fn drop(&mut self) {
        self.body.zeroize();
    }
}

impl std::fmt::Debug for SentDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SentDetail").field("summary", &self.summary).finish_non_exhaustive()
    }
}

/// Which sent messages to list, newest first.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, TS)]
#[serde(rename_all = "camelCase")]
#[ts(export, export_to = "../../../desktop/src/bindings/")]
pub struct SentQuery {
    /// Only those sent from this address (`addrKey` in hex).
    #[ts(optional)]
    pub addr_key: Option<String>,
    #[ts(optional)]
    pub limit: Option<u32>,
    pub offset: u32,
}

/// One of our `addrKey`s as the UI gives it (64 hex digits).
fn addr_key(text: &str) -> std::result::Result<[u8; 32], CoreError> {
    check_len(text, 2 * 32).map_err(|_| CoreError::InvalidInput)?;
    let mut key = [0u8; 32];
    hex::decode_to_slice(text, &mut key).map_err(|_| CoreError::InvalidInput)?;
    Ok(key)
}

impl SentQuery {
    pub fn filter(&self) -> std::result::Result<SentFilter, CoreError> {
        Ok(SentFilter {
            addr_key: self.addr_key.as_deref().map(addr_key).transpose()?,
            limit: Some(self.limit.unwrap_or(MAX_PAGE).min(MAX_PAGE)),
            offset: self.offset,
        })
    }
}

impl From<OutboxError> for AppError {
    fn from(error: OutboxError) -> Self {
        match error {
            OutboxError::Send(error) => AppError::Send(error),
            OutboxError::Recipient { position, error } => {
                AppError::Recipient(crate::app::views::RecipientError { position, error })
            }
            OutboxError::NotFound => AppError::Core(CoreError::NotFound),
            OutboxError::Store => AppError::Core(CoreError::Storage),
        }
    }
}

impl SendContext for Session {
    fn auth_seed(&self, address: &Address) -> Option<Zeroizing<[u8; 32]>> {
        sync_target(&self.keys, address).ok().map(|target| target.keys.auth_seed)
    }

    async fn resolve_recipient(&self, text: &str) -> std::result::Result<Recipient, DirectoryError> {
        let orchestrator = self.orchestrator().await.map_err(|_| DirectoryError::RegistryUnavailable)?;
        orchestrator.resolve_new_recipient(text).await
    }
}

impl Session {
    /// Sends a mail from our address `from_addr_key` (hex) to the NightMail addresses in `to` (1 to 10, in the order
    /// written), and returns it as stored (`sent`, `queued` while the others wait for their moment, or `failed` with
    /// the reason; with the boxes (always on), always `queued` and `waiting_turn`: it goes later, by itself). Errors only when nothing was stored or sent; one about a recipient says which. Its progress
    /// (checking a recipient created a moment ago) goes out with the operation id `op`. `reply_to`: the received
    /// message it answers (its id), signed into the mail when it is end-to-end mail of that same address and sender.
    pub async fn send_mail(
        &self,
        from_addr_key: String,
        to: Vec<String>,
        subject: String,
        body: Secret,
        reply_to: Option<i64>,
        op: u64,
    ) -> Result<SentView> {
        let from = addr_key(&from_addr_key)?;
        if to.len() > crate::mail::e2e::MAX_RECIPIENTS {
            return Err(SendError::TooManyRecipients.into());
        }
        if let Some(position) = to.iter().position(|text| text.len() > MAX_RECIPIENT_TEXT) {
            let position = u8::try_from(position).unwrap_or(u8::MAX);
            return Err(OutboxError::Recipient { position, error: SendError::RecipientInvalid }.into());
        }
        if subject.len() > MAX_SUBJECT_LENGTH {
            return Err(SendError::SubjectInvalid.into());
        }
        if body.0.len() > MAX_MAIL_LENGTH {
            return Err(SendError::MessageTooLarge.into());
        }
        let _op = self.enter("send_mail")?;
        let id = tracked(op, self.outbox.send(self, &from, &to, &subject, body.0, reply_to)).await?;
        self.sent_view(id).await
    }

    /// Delivers a message that is not `sent` again (same Message-ID and date) and returns its new state. Already
    /// sent, or the server asked to wait (`retryAt`): nothing goes out.
    pub async fn retry_sent(&self, id: i64) -> Result<SentView> {
        let _op = self.enter("retry_sent")?;
        self.outbox.retry(self, id).await?;
        self.sent_view(id).await
    }

    pub async fn list_sent(&self, query: SentQuery) -> Result<Vec<SentView>> {
        let filter = query.filter()?;
        let _op = self.enter("list_sent")?;
        let list = self.store.with(move |s| with_recipients(s, s.list_sent(&filter)?)).await?;
        Ok(self.views(&list))
    }

    fn views(&self, list: &[(SentSummary, Vec<SentRecipient>)]) -> Vec<SentView> {
        let paced = self.outbox.paced();
        let view = |(summary, to): &(SentSummary, Vec<SentRecipient>)| {
            SentView::new(summary, to, self.outbox.retry_at(summary.id))
                .paced(paced, self.outbox.waits_for_server(summary.id))
        };
        list.iter().map(view).collect()
    }

    /// Whether the operator's notice sends the mail of the conversations to the mailboxes now.
    pub fn mail_detoured(&self) -> bool {
        self.outbox.detoured()
    }

    /// The messages that failed while they waited for their turn and that the user was not told about yet (with
    /// «Casilleros privados» on; see `store::unsent`), oldest failure first. One with a recipient still waiting is not
    /// among them until it ends.
    pub async fn queue_failures(&self) -> Result<Vec<i64>> {
        let _op = self.enter("queue_failures")?;
        let read = |s: &crate::store::LocalStore| {
            let mut failed = Vec::new();
            for id in s.failed_unseen()? {
                let Some(message) = s.get_sent(id)? else { continue };
                let view = SentView::new(&message.summary, &s.sent_recipients(id)?, None);
                if view.status == SentStatusView::Failed {
                    failed.push(id);
                }
            }
            Ok(failed)
        };
        Ok(self.store.with(read).await?)
    }

    /// The user saw or closed that notice: only the messages it showed (`ids`) are forgotten. More than
    /// [`MAX_BULK_IDS`]: `InvalidInput`.
    pub async fn dismiss_queue_failures(&self, ids: Vec<i64>) -> Result<()> {
        if ids.len() > MAX_BULK_IDS {
            return Err(AppError::Core(CoreError::InvalidInput));
        }
        let _op = self.enter("dismiss_queue_failures")?;
        Ok(self.store.with(move |s| s.forget_failed_unseen(&ids)).await?)
    }

    /// How many are listed for that address (`addrKey` in hex), or for all.
    pub async fn count_sent(&self, addr_key_hex: Option<String>) -> Result<u64> {
        let key = addr_key_hex.as_deref().map(addr_key).transpose()?;
        let _op = self.enter("count_sent")?;
        Ok(self.store.with(move |s| s.count_sent(key.as_ref())).await?)
    }

    /// The conversation of our received message `id`: its received messages and the ones we sent in it.
    pub async fn get_thread(&self, id: i64) -> Result<ThreadView> {
        let _op = self.enter("get_thread")?;
        let (received, sent) = self
            .store
            .with(move |s| {
                let Some((thread, received)) = s.messages_in_thread_of(id)? else { return Ok(None) };
                Ok(Some((received, with_recipients(s, s.sent_in_thread(thread)?)?)))
            })
            .await?
            .ok_or(CoreError::NotFound)?;
        Ok(ThreadView {
            received: received.iter().map(crate::app::views::MessageView::from).collect(),
            sent: self.views(&sent),
        })
    }

    pub async fn get_sent(&self, id: i64) -> Result<SentDetail> {
        let _op = self.enter("get_sent")?;
        let found = self.store.with(move |s| Ok(s.get_sent(id)?.map(|m| (m, s.sent_recipients(id))))).await?;
        let (message, to) = found.ok_or(CoreError::NotFound)?;
        let summary = SentView::new(&message.summary, &to?, self.outbox.retry_at(id)).paced(self.outbox.paced(), self.outbox.waits_for_server(id));
        Ok(SentDetail { summary, body: message.body.as_str().to_owned() })
    }

    /// Deletes a sent message from this device for good.
    pub async fn delete_sent(&self, id: i64) -> Result<()> {
        let _op = self.enter("delete_sent")?;
        // Told to the profile's other installations (experimental, `crate::mail::devices`; nothing with it off).
        let named = self.store.with(move |s| s.get_sent(id)).await?.map(|m| (m.summary.message_id, m.summary.addr_key));
        self.outbox.delete(id).await?;
        if let Some((message_id, addr_key)) = named {
            self.devices.record_sent_deleted(message_id, addr_key).await;
        }
        Ok(())
    }

    async fn sent_view(&self, id: i64) -> Result<SentView> {
        let found = self.store.with(move |s| Ok(s.get_sent(id)?.map(|m| (m.summary, s.sent_recipients(id))))).await?;
        let (summary, to) = found.ok_or(CoreError::NotFound)?;
        Ok(SentView::new(&summary, &to?, self.outbox.retry_at(id)).paced(self.outbox.paced(), self.outbox.waits_for_server(id)))
    }
}

/// Each summary with its recipients.
fn with_recipients(
    s: &crate::store::LocalStore,
    list: Vec<SentSummary>,
) -> crate::store::Result<Vec<(SentSummary, Vec<SentRecipient>)>> {
    list.into_iter()
        .map(|summary| {
            let to = s.sent_recipients(summary.id)?;
            Ok((summary, to))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn summary(state: SentState) -> SentSummary {
        SentSummary {
            id: 4,
            message_id: [9; 16],
            addr_key: [0xab; 32],
            from_addr: "alice@nightmail.local".into(),
            to_addr: "bob@nightmail.local".into(),
            subject: "Hola".into(),
            sent_at: 1_900_000_000,
            state,
            in_reply_to: None,
        }
    }

    #[test]
    fn views_carry_state_and_reason_but_log_nothing_personal() {
        let failed = SentView::new(&summary(SentState::Failed(SendFailure::RateLimited)), &[], Some(77));
        let json = serde_json::to_value(&failed).unwrap();
        assert_eq!(json["status"], "failed");
        assert_eq!(json["failure"], "rateLimited");
        assert_eq!(json["retryAt"], 77);
        assert_eq!(json["addrKey"], "ab".repeat(32));
        assert_eq!(json["sentAt"], 1_900_000_000);
        assert_eq!(json["to"][0]["address"], "bob@nightmail.local");
        assert_eq!(json["to"][0]["failure"], "rateLimited");
        let sent = serde_json::to_value(SentView::new(&summary(SentState::Sent), &[], None)).unwrap();
        assert_eq!((sent["status"].as_str(), sent["failure"].is_null()), (Some("sent"), true));
        // Several: each with its own state, in order.
        let to = [("bob", SentState::Sent, None), ("carol", SentState::Queued, Some(90))].map(|(name, state, due_at)| {
            SentRecipient {
                position: 0,
                address: format!("{name}@nightmail.local"),
                addr_key: None,
                state,
                due_at,
                reply_hidden: false,
                delivery: Delivery::Unknown,
            }
        });
        let several = serde_json::to_value(SentView::new(&summary(SentState::Queued), &to, None)).unwrap();
        let seen: Vec<_> = several["to"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| (r["address"].clone(), r["status"].clone(), r["dueAt"].clone()))
            .collect();
        let expected: [(serde_json::Value, serde_json::Value, serde_json::Value); 2] = [
            ("bob@nightmail.local".into(), "sent".into(), serde_json::Value::Null),
            ("carol@nightmail.local".into(), "queued".into(), 90.into()),
        ];
        assert_eq!(seen, expected);

        let detail = SentDetail { summary: failed, body: "secreto".into() };
        let logged = format!("{detail:?}");
        assert!(!logged.contains("alice") && !logged.contains("bob") && !logged.contains("Hola"), "{logged}");
        assert!(!logged.contains("secreto"));
    }

    #[test]
    fn the_daily_limit_of_a_recipient_is_the_messages_failure() {
        let recipient = |state| SentRecipient {
            position: 0,
            address: "bob@nightmail.local".into(),
            addr_key: None,
            state,
            due_at: None,
            reply_hidden: false,
            delivery: Delivery::Unknown,
        };
        // The store keeps «rate-limited» for the message: its column does not know the daily limit.
        let stored = summary(SentState::Failed(SendFailure::RateLimited));
        let view = SentView::new(&stored, &[recipient(SentState::Failed(SendFailure::DailyLimit))], Some(9));
        let json = serde_json::to_value(&view).unwrap();
        let failures = (json["failure"].as_str(), json["to"][0]["failure"].as_str());
        assert_eq!(failures, (Some("dailyLimit"), Some("dailyLimit")));
        let other = SentView::new(&stored, &[recipient(SentState::Failed(SendFailure::RateLimited))], None);
        assert_eq!(other.failure, Some(SentFailureView::RateLimited));
        let sent = SentView::new(&summary(SentState::Sent), &[recipient(SentState::Sent)], None);
        assert_eq!(sent.failure, None);
    }

    /// The two ways a recipient's key can be missing reach the UI as themselves, though the message's own column
    /// says «recipient-key» for both.
    #[test]
    fn a_missing_key_and_a_key_that_does_not_match_are_told_apart() {
        let recipient = |state| SentRecipient {
            position: 0,
            address: "bob@nightmail.local".into(),
            addr_key: None,
            state,
            due_at: None,
            reply_hidden: false,
            delivery: Delivery::Unknown,
        };
        let stored = summary(SentState::Failed(SendFailure::RecipientKey));
        for (reason, code) in [(SendFailure::KeyUnavailable, "keyUnavailable"), (SendFailure::KeyMismatch, "keyMismatch")] {
            let view = SentView::new(&stored, &[recipient(SentState::Failed(reason))], None);
            let json = serde_json::to_value(&view).unwrap();
            assert_eq!((json["failure"].as_str(), json["to"][0]["failure"].as_str()), (Some(code), Some(code)));
        }
    }

    #[test]
    fn a_mail_to_several_shows_the_one_furthest_from_having_it() {
        let recipient = |state, delivery| SentRecipient {
            position: 0,
            address: "bob@nightmail.local".into(),
            addr_key: None,
            state,
            due_at: None,
            reply_hidden: false,
            delivery,
        };
        let shown = |message: SentState, list: &[(SentState, Delivery)]| {
            let list: Vec<_> = list.iter().map(|&(state, delivery)| recipient(state, delivery)).collect();
            SentView::new(&summary(message), &list, None).status
        };
        use {Delivery as D, SentState as S, SentStatusView as V};
        let failed = S::Failed(SendFailure::Network);
        assert_eq!(shown(S::Sent, &[(S::Sent, D::Received), (S::Sent, D::Received)]), V::Received);
        assert_eq!(shown(S::Sent, &[(S::Sent, D::Received), (S::Sent, D::Boxed)]), V::Boxed);
        assert_eq!(shown(S::Sent, &[(S::Sent, D::Boxed), (S::Sent, D::Unknown)]), V::Sent);
        assert_eq!(shown(S::Sent, &[(S::Sent, D::Unconfirmed), (S::Sent, D::Undelivered)]), V::Undelivered);
        assert_eq!(shown(S::Queued, &[(S::Sent, D::Received), (S::Queued, D::Unknown)]), V::Queued);
        assert_eq!(shown(failed, &[(S::Sent, D::Undelivered), (failed, D::Unknown)]), V::Failed);
        // Its answer was lost, but it got there.
        assert_eq!(shown(failed, &[(failed, D::Received)]), V::Received);
    }

    #[test]
    fn queries_are_checked_and_capped() {
        let all = SentQuery { limit: Some(10_000), ..Default::default() }.filter().unwrap();
        assert_eq!((all.addr_key, all.limit), (None, Some(MAX_PAGE)));
        let one = SentQuery { addr_key: Some("11".repeat(32)), ..Default::default() }.filter().unwrap();
        assert_eq!(one.addr_key, Some([0x11; 32]));
        for bad in ["zz".repeat(32), "11".repeat(31), "11".repeat(33)] {
            let query = SentQuery { addr_key: Some(bad), ..Default::default() };
            assert_eq!(query.filter().unwrap_err(), CoreError::InvalidInput);
        }
    }

    #[test]
    fn send_errors_reach_the_ui_as_their_own_codes() {
        let error = AppError::from(OutboxError::Send(SendError::RecipientForeignDomain));
        assert_eq!(serde_json::to_string(&error).unwrap(), r#"{"code":"recipientForeignDomain"}"#);
        assert_eq!(AppError::from(OutboxError::NotFound), AppError::Core(CoreError::NotFound));
        assert_eq!(AppError::from(OutboxError::Store), AppError::Core(CoreError::Storage));
    }
}
