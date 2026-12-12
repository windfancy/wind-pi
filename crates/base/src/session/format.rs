//! Session storage format: entry-tree helpers, file names and timestamps.

use std::collections::HashMap;
use std::io::BufRead;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};

use super::{EntryData, SessionEntry, SessionHeader};
use crate::types::{Message, now_millis};

/// Prefix of a compaction summary message.
pub const SUMMARY_PREFIX: &str = "Summary of earlier conversation:";

pub fn branch_of<'a>(entries: &'a [SessionEntry], leaf: Option<&str>) -> Vec<&'a SessionEntry> {
    let by_id: HashMap<&str, &SessionEntry> = entries
        .iter()
        .map(|entry| (entry.id.as_str(), entry))
        .collect();
    let mut chain = Vec::new();
    let mut current = leaf;
    while let Some(id) = current {
        let Some(entry) = by_id.get(id) else {
            break;
        };
        chain.push(*entry);
        current = entry.parent_id.as_deref();
    }
    chain.reverse();
    chain
}

/// Conversation messages on a branch; system entries and pre-compaction
/// history are skipped.
pub fn messages_of(branch: &[&SessionEntry]) -> Vec<Message> {
    let compaction = branch.iter().rev().find_map(|entry| match &entry.data {
        EntryData::Compaction {
            summary,
            first_kept_entry_id,
            ..
        } => Some((summary.clone(), first_kept_entry_id.clone())),
        _ => None,
    });

    let mut messages = Vec::new();
    if let Some((summary, _)) = &compaction {
        messages.push(Message::User {
            content: format!("{}\n{summary}", SUMMARY_PREFIX),
            images: Vec::new(),
            timestamp: 0,
        });
    }
    let keep_from = compaction.as_ref().map(|(_, id)| id.as_str());
    let mut keeping = compaction.is_none();
    for entry in branch {
        if !keeping {
            if Some(entry.id.as_str()) == keep_from {
                keeping = true;
            } else {
                continue;
            }
        }
        match &entry.data {
            EntryData::Message { message } => {
                if matches!(message, Message::System { .. }) {
                    continue;
                }
                messages.push(message.clone());
            }
            EntryData::BranchSummary { summary } => {
                messages.push(Message::User {
                    content: format!("Summary of the abandoned branch:\n{summary}"),
                    images: Vec::new(),
                    timestamp: 0,
                });
            }
            _ => {}
        }
    }
    messages
}

/// The latest `session_info` name on a branch.
pub fn session_name(branch: &[&SessionEntry]) -> Option<String> {
    branch.iter().rev().find_map(|entry| match &entry.data {
        EntryData::SessionInfo { name } => Some(name.clone()),
        _ => None,
    })
}

/// Parses a whole session file, tolerating one torn trailing line.
pub fn read_session(path: &Path) -> Result<(SessionHeader, Vec<SessionEntry>)> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("could not read {}", path.display()))?;
    let mut lines = text
        .lines()
        .filter(|line| !line.trim().is_empty())
        .peekable();
    let header_line = lines
        .next()
        .with_context(|| format!("{} is empty", path.display()))?;
    let header: SessionHeader = serde_json::from_str(header_line)
        .with_context(|| format!("could not parse the session header in {}", path.display()))?;
    if header.kind != "session" {
        bail!("{} is not a session file", path.display());
    }
    let mut entries = Vec::new();
    let mut index = 0usize;
    while let Some(line) = lines.next() {
        index += 1;
        let is_last = lines.peek().is_none();
        match serde_json::from_str::<SessionEntry>(line) {
            Ok(entry) => entries.push(entry),
            // A torn tail is what a concurrent append looks like from the
            // reader's side. Dropping the one unparseable trailing line beats
            // refusing to open the session at all; a broken line anywhere else
            // is still a real corruption error.
            Err(_) if is_last => break,
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("could not parse entry {} in {}", index, path.display())
                });
            }
        }
    }
    Ok((header, entries))
}

/// Reads the first line of a session file, for listings and path discovery.
pub fn read_header(path: &Path) -> Option<SessionHeader> {
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    serde_json::from_str(line.trim()).ok()
}

pub fn slug(id: &str) -> String {
    id.chars()
        .filter(|character| *character != '-')
        .take(8)
        .collect()
}

pub fn short_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or_default(),
    );
    format!("{:08x}", hasher.finish() as u32)
}

pub fn session_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for (index, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or_default()
                + index as u128,
        );
        chunk.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

/// `YYYY-MM-DD_HH-MM-SS` in the machine's local time zone, used as the session
/// file name prefix so a directory listing reads as a timeline.
///
/// The header timestamp stays UTC ISO 8601 so a session file reads the same on
/// any machine; only the file name follows the user's clock.
pub fn file_stamp() -> String {
    let (year, month, day, hour, minute, second) = local_parts().unwrap_or_else(utc_parts);
    format!("{year:04}-{month:02}-{day:02}_{hour:02}-{minute:02}-{second:02}")
}

/// `YYYY-MM-DD` in the machine's local time zone, the name of the report folder
/// component output is written into.
pub fn today_stamp() -> String {
    let (year, month, day, _, _, _) = local_parts().unwrap_or_else(utc_parts);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Local wall clock on Windows.
#[cfg(windows)]
pub fn local_parts() -> Option<(i64, u32, u32, u32, u32, u32)> {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::System::SystemInformation::GetLocalTime;
    let mut time: SYSTEMTIME = unsafe { std::mem::zeroed() };
    unsafe { GetLocalTime(&mut time) };
    Some((
        time.wYear as i64,
        time.wMonth as u32,
        time.wDay as u32,
        time.wHour as u32,
        time.wMinute as u32,
        time.wSecond as u32,
    ))
}

/// Local wall clock elsewhere.
#[cfg(unix)]
pub fn local_parts() -> Option<(i64, u32, u32, u32, u32, u32)> {
    let seconds = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs() as libc::time_t;
    let mut time: libc::tm = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::localtime_r(&seconds, &mut time) };
    if result.is_null() {
        return None;
    }
    Some((
        time.tm_year as i64 + 1900,
        time.tm_mon as u32 + 1,
        time.tm_mday as u32,
        time.tm_hour as u32,
        time.tm_min as u32,
        time.tm_sec as u32,
    ))
}

#[cfg(not(any(windows, unix)))]
pub fn local_parts() -> Option<(i64, u32, u32, u32, u32, u32)> {
    None
}

/// UTC fallback when the platform clock is unavailable.
pub fn utc_parts() -> (i64, u32, u32, u32, u32, u32) {
    let seconds = now_millis().div_euclid(1000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let seconds_of_day = seconds.rem_euclid(86_400);
    (
        year,
        month,
        day,
        (seconds_of_day / 3600) as u32,
        ((seconds_of_day % 3600) / 60) as u32,
        (seconds_of_day % 60) as u32,
    )
}

/// Formats Unix milliseconds as an ISO 8601 UTC timestamp.
pub fn ms_to_iso(milliseconds: i64) -> String {
    let seconds = milliseconds.div_euclid(1000);
    let millis = milliseconds.rem_euclid(1000);
    let days = seconds.div_euclid(86_400);
    let seconds_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{millis:03}Z",
        seconds_of_day / 3600,
        (seconds_of_day % 3600) / 60,
        seconds_of_day % 60
    )
}

/// Parses the ISO 8601 timestamps written by `ms_to_iso`.
pub fn iso_to_ms(text: &str) -> Option<i64> {
    let text = text.strip_suffix('Z').unwrap_or(text);
    let (date, time) = text.split_once('T')?;
    let mut date_parts = date.split('-');
    let year: i64 = date_parts.next()?.parse().ok()?;
    let month: u32 = date_parts.next()?.parse().ok()?;
    let day: u32 = date_parts.next()?.parse().ok()?;
    let mut time_parts = time.split(':');
    let hour: i64 = time_parts.next()?.parse().ok()?;
    let minute: i64 = time_parts.next()?.parse().ok()?;
    let seconds_part = time_parts.next()?;
    let (second, millis): (i64, i64) = match seconds_part.split_once('.') {
        Some((second, fraction)) => {
            let millis = format!("{fraction:0<3}")
                .chars()
                .take(3)
                .collect::<String>();
            (second.parse().ok()?, millis.parse().ok()?)
        }
        None => (seconds_part.parse().ok()?, 0),
    };
    let days = days_from_civil(year, month, day);
    Some(days * 86_400_000 + (hour * 3600 + minute * 60 + second) * 1000 + millis)
}

pub fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (year + i64::from(month <= 2), month as u32, day as u32)
}

pub fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = if month > 2 { month - 3 } else { month + 9 } as i64;
    let day_of_year = (153 * month_prime + 2) / 5 + day as i64 - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The entry type shown in the tree.
pub fn entry_kind(data: &EntryData) -> &'static str {
    match data {
        EntryData::Message { message } => match message {
            Message::User { .. } => "user",
            Message::Assistant(_) => "assistant",
            Message::ToolResult { .. } => "tool",
            Message::System { .. } => "system",
        },
        EntryData::ModelChange { .. } => "model",
        EntryData::ThinkingLevelChange { .. } => "thinking",
        EntryData::Compaction { .. } => "compaction",
        EntryData::BranchSummary { .. } => "branch",
        EntryData::Label { .. } => "label",
        EntryData::SessionInfo { .. } => "session",
        EntryData::PlanCreated { .. }
        | EntryData::PlanNodeChanged { .. }
        | EntryData::PlanReplaced { .. }
        | EntryData::PlanAnalysis { .. }
        | EntryData::PlanVerdict { .. }
        | EntryData::PlanGoalOutcome { .. } => "plan",
    }
}

/// A one-line summary of an entry for the tree.
pub fn entry_summary(data: &EntryData) -> String {
    let shorten = |text: &str| {
        let line = text.lines().next().unwrap_or_default().trim();
        if line.chars().count() <= 60 {
            line.to_string()
        } else {
            format!("{}...", line.chars().take(60).collect::<String>())
        }
    };
    match data {
        EntryData::Message { message } => match message {
            Message::User { content, .. } => shorten(content),
            Message::Assistant(assistant) => shorten(&assistant.text()),
            Message::ToolResult { content, .. } => shorten(content),
            Message::System { .. } => "(system prompt)".to_string(),
        },
        EntryData::ModelChange { model_id, .. } => model_id.clone(),
        EntryData::ThinkingLevelChange { thinking_level } => thinking_level.clone(),
        EntryData::Compaction { tokens_before, .. } => format!("before {tokens_before} tokens"),
        EntryData::BranchSummary { .. } => "branch summary".to_string(),
        EntryData::Label { label } => label.clone(),
        EntryData::SessionInfo { name } => name.clone(),
        EntryData::PlanCreated { plan } => {
            format!("{} ({} steps)", plan.objective, plan.nodes.len())
        }
        EntryData::PlanNodeChanged { node, status, .. } => {
            format!("{node}: {}", status.as_str())
        }
        EntryData::PlanReplaced { plan, reason } => {
            format!("replanned ({}): {}", reason, plan.objective)
        }
        EntryData::PlanAnalysis { analysis } => {
            format!(
                "analysis: {} done criteria",
                analysis.definition_of_done.len()
            )
        }
        EntryData::PlanVerdict { verdict } => format!(
            "verdict: {:.0}% complete, {:.0}% checks passed",
            verdict.completion_rate() * 100.0,
            verdict.pass_rate() * 100.0
        ),
        EntryData::PlanGoalOutcome { outcome } => {
            format!(
                "goal: {}",
                serde_json::to_string(outcome).unwrap_or_default()
            )
        }
    }
}
