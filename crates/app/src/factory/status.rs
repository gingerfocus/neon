//! The words Kamio uses for where work stands, each with its label, tone and icon.

use gpui_kit::{App, Div, assets::IconName};

use crate::brand::{self, Tone};

/// What independent reviews say, where a pull request is, or a synthesis's decision.
fn state(word: &str) -> (&str, Tone, IconName) {
    use IconName as I;
    match word {
        "unreviewed" => ("not reviewed", Tone::Neutral, I::ShieldQuestionMark),
        "verified" => ("verified", Tone::Ok, I::ShieldCheck),
        "corrections" | "minor_corrections" => ("corrections", Tone::Warn, I::PenLine),
        "inconclusive" => ("inconclusive", Tone::Neutral, I::ShieldQuestionMark),
        "disputed" => ("disputed", Tone::Bad, I::ShieldAlert),
        "objection" => ("objection", Tone::Bad, I::ShieldAlert),
        "refuted" => ("refuted", Tone::Bad, I::CircleX),
        "awaiting_export" => ("not exported", Tone::Accent, I::Upload),
        "export_failed" => ("export failed", Tone::Bad, I::TriangleAlert),
        "conflicts" => ("conflicts", Tone::Bad, I::TriangleAlert),
        "changes_requested" => ("changes requested", Tone::Warn, I::PenLine),
        "checks_failed" => ("checks failed", Tone::Bad, I::CircleX),
        "checks_running" => ("checks running", Tone::Info, I::Loader),
        "awaiting_review" => ("awaiting review", Tone::Accent, I::GitPullRequest),
        "ready_to_merge" => ("ready to merge", Tone::Ok, I::GitPullRequest),
        "merged" => ("merged", Tone::Ok, I::GitMerge),
        "closed" => ("PR closed", Tone::Bad, I::CircleX),
        "current" => ("current", Tone::Ok, I::Check),
        "recheck" => ("recheck", Tone::Warn, I::RefreshCw),
        "stale" => ("out of date", Tone::Bad, I::TriangleAlert),
        "withdrawn" => ("withdrawn", Tone::Bad, I::X),
        // A newer Kamio may say something else.
        other => (other, Tone::Neutral, I::Info),
    }
}

pub(super) fn state_badge(word: &str, cx: &App) -> Div {
    let (label, tone, icon) = state(word);
    brand::badge(tone, icon, label.replace('_', " "), cx)
}
