//! Factory: Kamio's issue board, its member API under `/api/v1/priv/factory`.
//!
//! The types mirror `kamio-common/src/board.rs` and the server's member replies. Words
//! the server may add to (kinds, statuses, verdicts) stay strings.

use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::{Client, Error, PUBLISH_TIMEOUT, QUICK_TIMEOUT, Result, encode_query, not_understood};

const API: &str = "/api/v1/priv/factory";
/// The most a JSON reply may be: a board holds up to 1,000 cards.
const JSON_LIMIT: u64 = 32 * 1024 * 1024;
/// The largest artifact Factory stores is a 50 MiB recording.
const ARTIFACT_LIMIT: u64 = 64 * 1024 * 1024;
/// The server holds a feed request at most this long.
pub const FEED_WAIT: u64 = 25;
/// What a card attachment may be, at most.
pub const ATTACHMENT_LIMIT: usize = 5 << 20;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Column {
    #[default]
    Loaded,
    Queued,
    Working,
    Review,
    Done,
}

impl Column {
    pub const ALL: [Column; 5] = [
        Column::Loaded,
        Column::Queued,
        Column::Working,
        Column::Review,
        Column::Done,
    ];

    pub fn title(self) -> &'static str {
        match self {
            Column::Loaded => "Loaded",
            Column::Queued => "Queued",
            Column::Working => "Working",
            Column::Review => "Review",
            Column::Done => "Done",
        }
    }

    /// Whether a member may ask for a move to `to`. Asking for Working is "run next".
    pub fn may_move(self, to: Column) -> bool {
        match to {
            Column::Loaded | Column::Queued => self != Column::Done,
            Column::Working => matches!(self, Column::Loaded | Column::Queued),
            Column::Done => self == Column::Review,
            Column::Review => false,
        }
    }
}

pub const CARD_KINDS: [&str; 4] = ["code", "research", "verify", "rank"];
pub const CARD_NEEDS: [&str; 3] = ["linux", "desktop", "gpu"];

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Card {
    pub id: String,
    pub title: String,
    pub repo: Option<String>,
    pub column: Column,
    pub kind: String,
    pub parent: Option<String>,
    pub inputs: Vec<String>,
    pub deps: Vec<String>,
    pub epoch: i64,
    pub rank: i64,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub needs: Vec<String>,
    pub summary: Option<String>,
    pub blocked: Option<String>,
    pub patch: Option<String>,
    pub messages: Vec<String>,
    pub delivered: i64,
    pub updated: i64,
    pub pool: Option<String>,
    pub study: Option<String>,
    /// What independent reviews say about the work now in Review.
    pub standing: Option<String>,
    /// The GitHub issue it was filed from.
    pub issue: Option<Issue>,
    /// The pull request that carries its patches.
    pub pull: Option<Pull>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Issue {
    pub repo: String,
    pub number: i64,
    pub url: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Pull {
    pub repo: String,
    pub branch: String,
    /// Where it stands, in one word.
    pub stage: String,
    /// Absent until GitHub has opened it.
    pub number: Option<i64>,
    pub url: Option<String>,
    /// Why the newest patch is not on GitHub.
    pub error: Option<String>,
    pub merged_by: Option<String>,
}

impl Card {
    /// Only code cards need a repository to be queued.
    pub fn can_queue(&self) -> bool {
        self.repo.is_some() || !(self.kind.is_empty() || self.kind == "code")
    }

    /// The moves a board offers for this card, the usual next one first.
    pub fn moves(&self) -> Vec<(Column, &'static str)> {
        let back = if self.column == Column::Review {
            "Send back"
        } else {
            "Queue"
        };
        [
            (Column::Queued, back),
            (Column::Working, "Run next"),
            (Column::Loaded, "Back to Loaded"),
            (Column::Done, "Mark done"),
        ]
        .into_iter()
        .filter(|&(to, _)| {
            to != self.column
                && self.column.may_move(to)
                && (self.column != Column::Loaded || self.can_queue())
        })
        .collect()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct NewCard {
    pub title: String,
    pub body: String,
    pub kind: String,
    pub parent: Option<String>,
    pub repo: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub needs: Vec<String>,
    pub queue: bool,
}

/// What the next claim of a card gets. `parent` and the rest are kept when `None`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Settings {
    pub repo: Option<String>,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub needs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
pub struct Organization {
    pub name: String,
    /// Whether this member owns it.
    pub owner: bool,
    pub members: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Workspace {
    pub organization: Option<Organization>,
    /// The other members' ids, told to the owner only.
    pub peers: Vec<String>,
    /// Attachments of the organization's cards: card, id and name.
    pub files: Vec<(String, String, String)>,
    /// Whether this member's Boat key is connected.
    pub connected: bool,
    /// Whether the server runs the built-in dispatcher.
    pub enabled: bool,
}

/// A change to the organization or to this member's Boat credentials.
#[derive(Clone, Serialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum WorkspaceChange {
    Create { name: String },
    Join { code: String },
    Invite,
    Leave,
    Remove { member: String },
    Transfer { member: String },
    Connect { key: String, template: String },
    Disconnect,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Seat {
    pub id: String,
    pub name: String,
    pub created: i64,
    pub last_used: i64,
    /// Told once, when the seat is made.
    pub token: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Event {
    pub seq: u32,
    pub at: i64,
    pub kind: String,
    pub name: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Artifact {
    pub id: String,
    pub epoch: i64,
    pub name: String,
    pub content_type: String,
    pub size: u64,
    pub created: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Timeline {
    pub epoch: i64,
    pub epochs: Vec<i64>,
    pub events: Vec<Event>,
    pub artifacts: Vec<Artifact>,
}

/// A report or note on a card.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CardFile {
    pub id: String,
    pub kind: String,
    pub name: String,
    pub head: i64,
    pub size: i64,
    pub withdrawn: bool,
    pub card: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CardDetail {
    pub card: Card,
    pub body: String,
    pub timeline: Timeline,
    /// Attachments: id and name.
    pub files: Vec<(String, String)>,
    pub notes: Vec<CardFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Revision {
    pub rev: i64,
    pub created: i64,
}

/// A citation from one revision of a file to another.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Reference {
    pub src: String,
    pub src_rev: i64,
    pub src_anchor: String,
    pub dst: String,
    pub dst_rev: i64,
    pub quote: String,
    pub rel: String,
    /// `current`, `recheck` or `stale`.
    pub status: String,
    #[serde(skip_serializing)]
    pub settled_mode: Option<String>,
    #[serde(skip_serializing)]
    pub settled_by: Option<String>,
    #[serde(skip_serializing)]
    pub confirmed_rev: Option<i64>,
    /// Only on the recheck list.
    #[serde(skip_serializing)]
    pub src_name: String,
    /// What asked for a recheck, for a reader.
    #[serde(skip_serializing)]
    pub reason: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct FileDetail {
    pub file: CardFile,
    pub rev: i64,
    /// The Markdown of this revision.
    pub content: String,
    /// Why `content` is empty although the file is not.
    pub not_shown: Option<String>,
    pub revisions: Vec<Revision>,
    pub refs_out: Vec<Reference>,
    pub refs_in: Vec<Reference>,
}

/// A file or citation that depends on a file, directly or through others.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Impact {
    pub src: String,
    pub src_rev: i64,
    pub src_name: String,
    pub rel: String,
    pub status: String,
    pub depth: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Verdict {
    pub id: String,
    pub epoch: i64,
    pub kind: String,
    pub mode: String,
    pub verdict: String,
    pub stale: bool,
    pub original_verdict: Option<String>,
    pub summary: String,
    pub log_pin: Option<String>,
    pub lab_name: String,
    pub created: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Check {
    pub id: String,
    pub epoch: i64,
    pub kind: String,
    pub status: String,
    pub created: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Override {
    pub epoch: i64,
    pub user_name: String,
    pub reason: String,
    pub created: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Verification {
    pub verdicts: Vec<Verdict>,
    pub checks: Vec<Check>,
    pub overrides: Vec<Override>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PackEntry {
    pub file: String,
    pub name: String,
    pub score: f64,
    pub reason: String,
    pub size: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Pack {
    pub graph_version: String,
    pub weights: Value,
    pub budget_bytes: i64,
    pub used_bytes: i64,
    pub entries: Vec<PackEntry>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
pub struct ContextPack {
    pub pack: Pack,
    pub stale: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Lab {
    pub name: String,
    pub last_seen: i64,
    pub version: String,
}

/// The organization's worker pool, which starts agents by itself.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Pool {
    /// `active`, `paused`, `draining` or `stopped`.
    pub state: String,
    /// Whether its coordinator reports.
    pub connected: bool,
    /// Why no worker is being started.
    pub idle: Option<Idle>,
    pub workers: Vec<Worker>,
}

impl Pool {
    pub fn running(&self) -> usize {
        self.workers.iter().filter(|w| w.ended.is_none()).count()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Idle {
    pub reason: String,
    pub detail: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Worker {
    pub id: String,
    pub ended: Option<i64>,
}

/// The organization's reports and notes, and the links between them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Corpus {
    /// Changes when anything in it does.
    pub version: String,
    pub nodes: Vec<CorpusNode>,
    pub edges: Vec<CorpusEdge>,
    pub unresolved: Vec<UnresolvedLink>,
    /// Accepted syntheses. Each stands for the files it covers.
    pub syntheses: Vec<CorpusSynthesis>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CorpusNode {
    pub id: String,
    pub name: String,
    /// `report` or `note`.
    pub kind: String,
    pub head: i64,
    pub card: Option<String>,
    pub withdrawn: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CorpusEdge {
    pub src: String,
    pub dst: String,
    /// `supports`, `attacks` or `depends`.
    pub rel: String,
    pub status: String,
}

/// A name in a file that no file, or more than one, goes by.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct UnresolvedLink {
    pub src: String,
    pub target: String,
    /// `missing` or `ambiguous`.
    pub reason: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CorpusSynthesis {
    pub study: String,
    pub name: String,
    pub rev: i64,
    pub stale: bool,
    pub files: Vec<CoveredFile>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CoveredFile {
    pub file: String,
    pub rel: String,
    pub status: String,
}

/// One revision of what a study concludes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Synthesis {
    pub rev: i64,
    /// Markdown.
    pub body: String,
    pub conclusions: Vec<Conclusion>,
    /// Files it sums up that no conclusion names.
    pub covers: Vec<Evidence>,
    pub decision: Option<Decision>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Conclusion {
    pub text: String,
    /// The worst status among its evidence.
    pub status: String,
    pub evidence: Vec<Evidence>,
    /// What speaks against it.
    pub challenges: Vec<Evidence>,
}

/// An exact revision of a file, with what has become of it since.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Evidence {
    pub file: String,
    pub rev: i64,
    pub name: String,
    pub head: i64,
    pub withdrawn: bool,
    pub standing: String,
    /// The newest revision says something else.
    pub changed: bool,
}

/// What a member decided about a synthesis.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Decision {
    pub accepted: bool,
    pub reason: Option<String>,
    pub by: String,
    pub at: i64,
}

/// Independent reviews of a card's work, and those the card itself gave.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct CardReviews {
    pub received: Vec<Review>,
    pub given: Vec<Review>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Review {
    pub id: String,
    /// The reviewer's card.
    pub card: String,
    pub rev: i64,
    /// The card whose work it is about.
    pub subject: Option<String>,
    pub verdict: String,
    pub summary: String,
    pub findings: Vec<Finding>,
    /// How sure Kamio is that the reviewer is not an author.
    pub confidence: String,
    /// Whether it counts under the organization's policy.
    pub independent: bool,
    pub superseded: bool,
    /// The work has moved past the reviewed revision.
    pub outdated: bool,
    pub resolution: Option<Resolution>,
    pub created: i64,
}

impl Review {
    /// Whether it says something that a member may still settle.
    pub fn open(&self) -> bool {
        self.verdict != "verified"
            && self.independent
            && !self.superseded
            && self.resolution.is_none()
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Finding {
    pub detail: String,
    pub quote: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Resolution {
    pub by: String,
    pub reason: String,
}

/// Where a claim got to, for whoever holds the card next.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Checkpoint {
    pub epoch: i64,
    pub at: i64,
    pub milestone: String,
    pub hypothesis: Option<String>,
    pub failed_approaches: Vec<String>,
    pub next_action: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Change {
    pub seq: i64,
    pub card: String,
    pub epoch: i64,
    pub change: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Feed {
    /// Pass this as `after` next time.
    pub cursor: i64,
    /// Changes were missed: read the board again.
    pub reset: bool,
    pub changes: Vec<Change>,
}

fn card_path(id: &str) -> String {
    format!("{API}/cards/{}", encode_query(id))
}

fn file_path(id: &str) -> String {
    format!("{API}/files/{}", encode_query(id))
}

impl Client {
    fn factory_read<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        let reply = self.authed("GET", path, None, QUICK_TIMEOUT, JSON_LIMIT)?;
        parse(&reply.body, reply.status)
    }

    fn factory_write<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T> {
        let body = serde_json::to_string(body).map_err(|_| Error::Invalid("bad request"))?;
        let reply = self.authed_json(method, path, &body)?;
        parse(&reply.body, reply.status)
    }

    fn factory_act(&self, method: &str, path: &str) -> Result<()> {
        let body = (method == "POST").then_some(("application/json", "{}"));
        self.authed(method, path, body, QUICK_TIMEOUT, JSON_LIMIT)
            .map(drop)
    }

    pub fn factory_workspace(&self) -> Result<Workspace> {
        self.factory_read(&format!("{API}/workspace"))
    }

    /// Returns the invitation code, for [`WorkspaceChange::Invite`].
    pub fn factory_change(&self, change: &WorkspaceChange) -> Result<Option<String>> {
        let reply: Value = self.factory_write("POST", &format!("{API}/workspace"), change)?;
        Ok(reply["code"].as_str().map(str::to_owned))
    }

    pub fn factory_cards(&self) -> Result<Vec<Card>> {
        self.factory_read(&format!("{API}/cards"))
    }

    pub fn factory_card(&self, id: &str) -> Result<CardDetail> {
        self.factory_read(&card_path(id))
    }

    pub fn factory_create(&self, card: &NewCard) -> Result<Card> {
        self.factory_write("POST", &format!("{API}/cards"), card)
    }

    pub fn factory_configure(&self, id: &str, settings: &Settings) -> Result<Card> {
        self.factory_write("PUT", &card_path(id), settings)
    }

    /// Moving to Done without a passing verdict needs `override_reason`.
    pub fn factory_move(
        &self,
        id: &str,
        to: Column,
        override_reason: Option<&str>,
    ) -> Result<Card> {
        let body = match override_reason {
            Some(reason) => json!({ "column": to, "override_reason": reason }),
            None => json!({ "column": to }),
        };
        self.factory_write("POST", &format!("{}/move", card_path(id)), &body)
    }

    pub fn factory_message(&self, id: &str, text: &str) -> Result<Card> {
        let path = format!("{}/messages", card_path(id));
        self.factory_write("POST", &path, &json!({ "text": text }))
    }

    pub fn factory_remove(&self, id: &str) -> Result<()> {
        self.factory_act("DELETE", &card_path(id))
    }

    /// Removes every Done card.
    pub fn factory_clear(&self) -> Result<()> {
        self.factory_act("POST", &format!("{API}/cards/clear"))
    }

    pub fn factory_attach(&self, card: &str, name: &str, bytes: &[u8]) -> Result<()> {
        if bytes.len() > ATTACHMENT_LIMIT {
            return Err(Error::Invalid("attachments are limited to 5 MiB"));
        }
        let path = format!(
            "{}/attachments?name={}",
            card_path(card),
            encode_query(name)
        );
        self.authed_bytes(
            "PUT",
            &path,
            Some(("application/octet-stream", bytes)),
            PUBLISH_TIMEOUT,
            JSON_LIMIT,
        )
        .map(drop)
    }

    /// The bytes of an attachment, patch, screenshot or recording of a card.
    pub fn factory_artifact(&self, card: &str, artifact: &str) -> Result<Vec<u8>> {
        let path = format!("{}/artifacts/{}", card_path(card), encode_query(artifact));
        let reply = self.authed("GET", &path, None, PUBLISH_TIMEOUT, ARTIFACT_LIMIT)?;
        Ok(reply.body)
    }

    /// What one claim of a card did; the newest claim if `epoch` is `None`.
    pub fn factory_timeline(&self, card: &str, epoch: Option<i64>) -> Result<Timeline> {
        let query = epoch.map_or_else(String::new, |epoch| format!("?epoch={epoch}"));
        self.factory_read(&format!("{}/timeline{query}", card_path(card)))
    }

    pub fn factory_verification(&self, card: &str) -> Result<Verification> {
        self.factory_read(&format!("{}/verdicts", card_path(card)))
    }

    pub fn factory_verdict_log(&self, card: &str, verdict: &str) -> Result<String> {
        let path = format!("{}/verdicts/{}/log", card_path(card), encode_query(verdict));
        let reply = self.authed("GET", &path, None, QUICK_TIMEOUT, JSON_LIMIT)?;
        Ok(String::from_utf8_lossy(&reply.body).into_owned())
    }

    /// Asks the verification lab to check a card in Review again.
    pub fn factory_recheck_card(&self, card: &str) -> Result<()> {
        self.factory_act("POST", &format!("{}/checks", card_path(card)))
    }

    pub fn factory_context(&self, card: &str) -> Result<Option<ContextPack>> {
        self.factory_read(&format!("{}/context", card_path(card)))
    }

    pub fn factory_file(&self, id: &str, rev: Option<i64>) -> Result<FileDetail> {
        let query = rev.map_or_else(String::new, |rev| format!("?rev={rev}"));
        self.factory_read(&format!("{}{query}", file_path(id)))
    }

    pub fn factory_withdraw(&self, file: &str) -> Result<()> {
        self.factory_act("POST", &format!("{}/withdraw", file_path(file)))
    }

    /// Deletes a withdrawn file for good.
    pub fn factory_delete_file(&self, file: &str) -> Result<()> {
        self.factory_act("DELETE", &file_path(file))
    }

    pub fn factory_impact(&self, file: &str) -> Result<Vec<Impact>> {
        self.factory_read(&format!("{}/impact", file_path(file)))
    }

    /// Citations that need checking again.
    pub fn factory_rechecks(&self) -> Result<Vec<Reference>> {
        self.factory_read(&format!("{API}/rechecks"))
    }

    /// Records, under this member's name, whether a citation still holds.
    pub fn factory_settle(&self, reference: &Reference, holds: bool) -> Result<()> {
        let mut body =
            serde_json::to_value(reference).map_err(|_| Error::Invalid("bad reference"))?;
        body["status"] = json!(if holds { "current" } else { "stale" });
        if let Some(map) = body.as_object_mut() {
            map.remove("quote");
        }
        self.factory_write::<Value>("POST", &format!("{API}/refs/settle"), &body)
            .map(drop)
    }

    pub fn factory_seats(&self) -> Result<Vec<Seat>> {
        self.factory_read(&format!("{API}/seats"))
    }

    pub fn factory_new_seat(&self, name: &str) -> Result<Seat> {
        self.factory_write("POST", &format!("{API}/seats"), &json!({ "name": name }))
    }

    pub fn factory_revoke_seat(&self, id: &str) -> Result<()> {
        self.factory_act("DELETE", &format!("{API}/seats/{}", encode_query(id)))
    }

    pub fn factory_lab(&self) -> Result<Option<Lab>> {
        self.factory_read(&format!("{API}/lab"))
    }

    pub fn factory_remove_lab(&self) -> Result<()> {
        self.factory_act("DELETE", &format!("{API}/lab"))
    }

    /// `None` if the organization has not set one up.
    pub fn factory_pool(&self) -> Result<Option<Pool>> {
        self.factory_read(&format!("{API}/pool"))
    }

    pub fn factory_graph(&self) -> Result<Corpus> {
        self.factory_read(&format!("{API}/graph"))
    }

    pub fn factory_synthesis(&self, study: &str, rev: i64) -> Result<Synthesis> {
        let study = encode_query(study);
        self.factory_read(&format!("{API}/studies/{study}/syntheses?rev={rev}"))
    }

    pub fn factory_reviews(&self, card: &str) -> Result<CardReviews> {
        self.factory_read(&format!("{}/reviews", card_path(card)))
    }

    /// Closes a review's verdict. The reason is recorded under this member's name.
    pub fn factory_resolve(&self, review: &str, reason: &str) -> Result<()> {
        let path = format!("{API}/reviews/{}/resolve", encode_query(review));
        self.factory_write::<Value>("POST", &path, &json!({ "reason": reason }))
            .map(drop)
    }

    /// Newest first.
    pub fn factory_checkpoints(&self, card: &str) -> Result<Vec<Checkpoint>> {
        self.factory_read(&format!("{}/checkpoints", card_path(card)))
    }

    /// Board changes after `after`, or only the cursor to start from if `None`.
    /// Waits up to `wait` seconds for a change.
    pub fn factory_feed(&self, after: Option<i64>, wait: u64) -> Result<Feed> {
        let wait = wait.min(FEED_WAIT);
        let after = after.map_or_else(String::new, |after| format!("&after={after}"));
        let path = format!("{API}/events?wait={wait}{after}");
        let timeout = Duration::from_secs(wait) + QUICK_TIMEOUT;
        let reply = self.authed("GET", &path, None, timeout, JSON_LIMIT)?;
        parse(&reply.body, reply.status)
    }
}

fn parse<T: DeserializeOwned>(body: &[u8], status: u16) -> Result<T> {
    serde_json::from_slice(body).map_err(|_| not_understood(status))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_board_offers_the_same_moves_as_kamio() {
        let card = |column, repo: Option<&str>, kind: &str| Card {
            column,
            repo: repo.map(Into::into),
            kind: kind.into(),
            ..Card::default()
        };
        let labels = |card: Card| card.moves().into_iter().map(|m| m.1).collect::<Vec<_>>();
        assert!(labels(card(Column::Loaded, None, "code")).is_empty());
        assert_eq!(
            labels(card(Column::Loaded, None, "research")),
            ["Queue", "Run next"]
        );
        assert_eq!(
            labels(card(Column::Working, Some("a/b"), "code")),
            ["Queue", "Back to Loaded"]
        );
        assert_eq!(
            labels(card(Column::Review, Some("a/b"), "code")),
            ["Send back", "Back to Loaded", "Mark done"]
        );
        assert!(labels(card(Column::Done, Some("a/b"), "code")).is_empty());
    }

    #[test]
    fn replies_with_unknown_and_missing_fields_are_understood() {
        let card: Card = serde_json::from_str(
            r#"{"id":"c","title":"T","repo":null,"column":"review","epoch":2,"new_field":1}"#,
        )
        .unwrap();
        assert_eq!((card.column, card.epoch), (Column::Review, 2));
        let feed: Feed = serde_json::from_str(r#"{"cursor":7,"reset":true}"#).unwrap();
        assert_eq!((feed.cursor, feed.reset), (7, true));
    }

    #[test]
    fn settling_sends_the_reference_with_the_new_status() {
        let reference = Reference {
            src: "a".into(),
            status: "recheck".into(),
            quote: "q".into(),
            src_name: "n".into(),
            ..Reference::default()
        };
        let sent = serde_json::to_value(&reference).unwrap();
        assert!(sent.get("src_name").is_none() && sent.get("settled_by").is_none());
    }
}
