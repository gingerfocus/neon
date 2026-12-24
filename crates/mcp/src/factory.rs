//! Factory tools: read the board, file a card and leave a message for its agent.
//!
//! Nothing here starts, stops or finishes work. A card filed by an agent stays in
//! Loaded until a person queues it.

use neon_kamio::{
    Client,
    factory::{CARD_KINDS, Column, NewCard},
};
use serde_json::{Map, Value, json};

use crate::tools::{Args, Failed, Outcome, annotations, tool};

/// The newest events a read shows.
const EVENTS: usize = 30;

pub fn is_factory(name: &str) -> bool {
    matches!(
        name,
        "kamio_factory_list"
            | "kamio_factory_read"
            | "kamio_factory_create"
            | "kamio_factory_message"
    )
}

pub fn definitions() -> Vec<Value> {
    vec![
        tool(
            "kamio_factory_list",
            "List Factory cards",
            "Lists the cards on the owner's Kamio Factory board, lane by lane: id, kind, repository, title, what reviews and its pull request say, and why a card is blocked.",
            json!({
                "column": {"type": "string", "enum": ["loaded", "queued", "working", "review", "done"], "description": "Optional: only this lane."},
            }),
            &[],
            annotations(true, false, true, true),
        ),
        tool(
            "kamio_factory_read",
            "Read a Factory card",
            "Reads one Factory card: its issue, progress, reviews, pull request, messages, recent timeline, attachments and reports. Pass `report` (a report's id from the card) to read that report instead.",
            json!({
                "card": {"type": "string", "description": "The card's id."},
                "report": {"type": "string", "description": "Optional id of a report or note on the card."},
            }),
            &["card"],
            annotations(true, false, true, true),
        ),
        tool(
            "kamio_factory_create",
            "File a Factory card",
            "Files a new card in the Loaded lane of the owner's Factory board. It is not queued: the owner decides what runs.",
            json!({
                "title": {"type": "string", "description": "A short title."},
                "body": {"type": "string", "description": "The issue, in Markdown."},
                "kind": {"type": "string", "enum": CARD_KINDS, "default": "code"},
                "repo": {"type": "string", "description": "Optional owner/repo or URL."},
                "parent": {"type": "string", "description": "Optional parent card id."},
            }),
            &["title"],
            annotations(false, false, false, true),
        ),
        tool(
            "kamio_factory_message",
            "Message a Factory card",
            "Leaves a message for the agent working a card. Kamio takes messages for cards that are queued or working.",
            json!({
                "card": {"type": "string", "description": "The card's id."},
                "text": {"type": "string", "description": "The message."},
            }),
            &["card", "text"],
            annotations(false, false, false, true),
        ),
    ]
}

fn kamio(error: neon_kamio::Error) -> Failed {
    Failed(error.to_string())
}

pub fn call(client: &Client, name: &str, arguments: &Map<String, Value>) -> Outcome {
    match name {
        "kamio_factory_list" => list(client, arguments),
        "kamio_factory_read" => read(client, arguments),
        "kamio_factory_create" => create(client, arguments),
        "kamio_factory_message" => message(client, arguments),
        _ => Err(Failed(format!("Unknown tool: {name}"))),
    }
}

fn list(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(arguments, &["column"])?;
    let only = args.optional_text("column")?;
    if let Some(only) = only
        && !Column::ALL
            .iter()
            .any(|c| c.title().eq_ignore_ascii_case(only))
    {
        return Err(Failed(
            "`column` is loaded, queued, working, review or done".into(),
        ));
    }
    let cards = client.factory_cards().map_err(kamio)?;
    let mut lines = Vec::new();
    for column in Column::ALL {
        if only.is_some_and(|only| !column.title().eq_ignore_ascii_case(only)) {
            continue;
        }
        let mut lane: Vec<_> = cards.iter().filter(|c| c.column == column).collect();
        if lane.is_empty() {
            continue;
        }
        lane.sort_by_key(|c| (c.rank, c.updated));
        lines.push(format!("## {} ({})", column.title(), lane.len()));
        for card in lane {
            let mut line = format!("- {} [{}] {}", card.id, card.kind, card.title);
            if let Some(repo) = &card.repo {
                line.push_str(&format!(" ({repo})"));
            }
            for word in [
                card.standing.as_deref(),
                card.pull.as_ref().map(|p| p.stage.as_str()),
            ]
            .into_iter()
            .flatten()
            {
                line.push_str(&format!(" — {}", word.replace('_', " ")));
            }
            if let Some(blocked) = &card.blocked {
                line.push_str(&format!(" — blocked: {blocked}"));
            }
            lines.push(line);
        }
    }
    if lines.is_empty() {
        lines.push("No cards.".into());
    }
    Ok(vec![lines.join("\n")])
}

fn read(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(arguments, &["card", "report"])?;
    let id = args.text("card")?;
    let detail = client.factory_card(id).map_err(kamio)?;
    if let Some(report) = args.optional_text("report")? {
        if !detail.notes.iter().any(|n| n.id == report) {
            return Err(Failed("that card has no report with this id".into()));
        }
        let found = client.factory_file(report, None).map_err(kamio)?;
        return Ok(vec![format!(
            "{} (revision {})\n\n{}",
            found.file.name, found.rev, found.content
        )]);
    }
    let card = &detail.card;
    let mut lines = vec![
        format!("title: {}", card.title),
        format!("column: {}", card.column.title()),
        format!("kind: {}", card.kind),
    ];
    if let Some(repo) = &card.repo {
        lines.push(format!("repo: {repo}"));
    }
    if let Some(standing) = &card.standing {
        lines.push(format!("reviews: {}", standing.replace('_', " ")));
    }
    if let Some(issue) = &card.issue {
        lines.push(format!("github issue: {}", issue.url));
    }
    if let Some(pull) = &card.pull {
        let at = pull.url.as_ref().unwrap_or(&pull.branch);
        lines.push(format!(
            "pull request: {} ({at})",
            pull.stage.replace('_', " ")
        ));
    }
    if let Some(summary) = &card.summary {
        lines.push(format!("progress: {summary}"));
    }
    if let Some(blocked) = &card.blocked {
        lines.push(format!("blocked: {blocked}"));
    }
    lines.push(format!("\n## Issue\n{}", detail.body));
    if !card.messages.is_empty() {
        lines.push("\n## Messages".into());
        lines.extend(card.messages.iter().map(|m| format!("- {m}")));
    }
    let events = &detail.timeline.events;
    if !events.is_empty() {
        lines.push("\n## Timeline".into());
        for event in &events[events.len().saturating_sub(EVENTS)..] {
            lines.push(format!("- {} {} {}", event.kind, event.name, event.text));
        }
    }
    if !detail.files.is_empty() {
        lines.push("\n## Attachments".into());
        lines.extend(detail.files.iter().map(|(_, name)| format!("- {name}")));
    }
    if !detail.notes.is_empty() {
        lines.push("\n## Reports and notes".into());
        for note in &detail.notes {
            lines.push(format!("- {} ({}, id {})", note.name, note.kind, note.id));
        }
    }
    Ok(vec![lines.join("\n")])
}

fn create(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(arguments, &["title", "body", "kind", "repo", "parent"])?;
    let title = args.text("title")?.trim().to_owned();
    if title.is_empty() {
        return Err(Failed("`title` is blank.".into()));
    }
    let kind = args.optional_text("kind")?.unwrap_or(CARD_KINDS[0]);
    if !CARD_KINDS.contains(&kind) {
        return Err(Failed(format!(
            "`kind` is one of {}",
            CARD_KINDS.join(", ")
        )));
    }
    let card = NewCard {
        title,
        body: args.optional_text("body")?.unwrap_or_default().to_owned(),
        kind: kind.to_owned(),
        parent: args.optional_text("parent")?.map(str::to_owned),
        repo: args.optional_text("repo")?.map(str::to_owned),
        model: None,
        effort: None,
        needs: vec!["linux".into()],
        queue: false,
    };
    let card = client.factory_create(&card).map_err(kamio)?;
    Ok(vec![format!(
        "Filed in Loaded.\nid: {}\nlink: neon://factory/cards/{}",
        card.id, card.id
    )])
}

fn message(client: &Client, arguments: &Map<String, Value>) -> Outcome {
    let args = Args::new(arguments, &["card", "text"])?;
    let (card, text) = (args.text("card")?, args.text("text")?.trim());
    if text.is_empty() {
        return Err(Failed("`text` is blank.".into()));
    }
    client.factory_message(card, text).map_err(kamio)?;
    Ok(vec!["Sent.".into()])
}
