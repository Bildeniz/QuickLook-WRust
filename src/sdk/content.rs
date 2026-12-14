use serde::{Deserialize, Serialize};

use super::{ProtocolError, valid_identifier};

pub const MAX_DISPLAY_BYTES: usize = 256 * 1024;
const MAX_DOCUMENT_BYTES: usize = 256 * 1024;
const MAX_ACTIONS: usize = 16;
const MAX_LABEL: usize = 512;
const MAX_COLUMNS: usize = 32;
const MAX_ROWS: usize = 1_000;
const MAX_TREE_DEPTH: usize = 16;
const MAX_SPANS: usize = 4_096;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Document {
    pub content: Content,
    #[serde(default)]
    pub actions: Vec<Action>,
    #[serde(default)]
    pub severity: Severity,
    #[serde(default)]
    pub presentation: Presentation,
}

impl Document {
    pub fn text(text: String) -> Self {
        Self::new(Content::Text {
            text,
            spans: Vec::new(),
        })
    }

    pub fn metadata(summary: String) -> Self {
        Self::new(Content::Metadata {
            summary,
            fields: Vec::new(),
        })
    }

    pub fn new(content: Content) -> Self {
        Self {
            content,
            actions: Vec::new(),
            severity: Severity::Normal,
            presentation: Presentation::default(),
        }
    }

    /// An accessible plain-text fallback for all supported document types.
    pub fn display_text(&self) -> String {
        let mut display = PlainText::default();
        match &self.content {
            Content::Metadata { summary, fields } => {
                display.push(summary);
                for field in fields.iter().take(MAX_ROWS) {
                    display.push("\n");
                    display.push(&field.label);
                    display.push(": ");
                    display.push(&field.value);
                }
            }
            Content::Text { text, .. } => display.push(text),
            Content::Table { columns, rows } => {
                display.cells(columns);
                for row in rows.iter().take(MAX_ROWS) {
                    display.push("\n");
                    display.cells(row);
                }
            }
            Content::Tree { nodes } => {
                let mut depths = Vec::new();
                for (index, node) in nodes.iter().take(MAX_ROWS).enumerate() {
                    let depth = node
                        .parent
                        .and_then(|parent| depths.get(parent as usize))
                        .copied()
                        .unwrap_or(0usize);
                    depths.push((depth + 1).min(MAX_TREE_DEPTH));
                    if index != 0 {
                        display.push("\n");
                    }
                    for _ in 0..depth {
                        display.push("  ");
                    }
                    display.push(&node.label);
                }
            }
            Content::Image {
                description,
                width,
                height,
                ..
            } => {
                display.push(&format!("Image, {width} × {height}\n"));
                display.push(description);
            }
            Content::Pages {
                current,
                total,
                description,
                ..
            } => {
                display.push(&format!("Page {current} of {total}\n"));
                display.push(description);
            }
            Content::Media {
                description,
                position_ms,
                duration_ms,
                playing,
            } => {
                let state = if *playing { "Playing" } else { "Paused" };
                display.push(&format!("{state}, {} s", position_ms / 1_000));
                if let Some(duration) = duration_ms {
                    display.push(&format!(" / {} s", duration / 1_000));
                }
                display.push("\n");
                display.push(description);
            }
        }
        display.finish()
    }

    pub(crate) fn validate(&self, has_asset: impl Fn(&str) -> bool) -> Result<(), ProtocolError> {
        let mut budget = TextBudget::default();
        if self.actions.len() > MAX_ACTIONS {
            return Err(ProtocolError::Limit("document actions"));
        }
        for action in &self.actions {
            action.validate()?;
        }
        if let Some(title) = &self.presentation.title {
            budget.label(title)?;
        }
        for dimension in [
            self.presentation.preferred_width,
            self.presentation.preferred_height,
        ]
        .into_iter()
        .flatten()
        {
            if !(1..=4096).contains(&dimension) {
                return Err(ProtocolError::Invalid("preferred dimension"));
            }
        }

        match &self.content {
            Content::Metadata { summary, fields } => {
                budget.text(summary)?;
                if fields.len() > MAX_ROWS {
                    return Err(ProtocolError::Limit("metadata fields"));
                }
                for field in fields {
                    budget.label(&field.label)?;
                    budget.text(&field.value)?;
                }
            }
            Content::Text { text, spans } => {
                budget.text(text)?;
                if spans.len() > MAX_SPANS {
                    return Err(ProtocolError::Limit("text spans"));
                }
                let mut previous_end = 0;
                for span in spans {
                    let start = span.start as usize;
                    let end = span.end as usize;
                    if start < previous_end
                        || end <= start
                        || !text.is_char_boundary(start)
                        || !text.is_char_boundary(end)
                    {
                        return Err(ProtocolError::Invalid("span UTF-8 range"));
                    }
                    previous_end = end;
                }
            }
            Content::Table { columns, rows } => {
                if columns.is_empty() || columns.len() > MAX_COLUMNS || rows.len() > MAX_ROWS {
                    return Err(ProtocolError::Limit("table dimensions"));
                }
                for column in columns {
                    budget.label(column)?;
                }
                for row in rows {
                    if row.len() != columns.len() {
                        return Err(ProtocolError::Invalid("table row width"));
                    }
                    for cell in row {
                        budget.text(cell)?;
                    }
                }
            }
            Content::Tree { nodes } => {
                if nodes.len() > MAX_ROWS {
                    return Err(ProtocolError::Limit("tree nodes"));
                }
                let mut depths = Vec::with_capacity(nodes.len());
                for node in nodes {
                    budget.label(&node.label)?;
                    let depth = match node.parent {
                        Some(parent) => depths
                            .get(parent as usize)
                            .copied()
                            .ok_or(ProtocolError::Invalid("tree parent"))?,
                        None => 0,
                    } + 1;
                    if depth > MAX_TREE_DEPTH {
                        return Err(ProtocolError::Limit("tree depth"));
                    }
                    depths.push(depth);
                }
            }
            Content::Image {
                asset,
                description,
                width,
                height,
            } => {
                budget.label(description)?;
                if *width == 0
                    || *height == 0
                    || u64::from(*width) * u64::from(*height) > 32_000_000
                {
                    return Err(ProtocolError::Limit("image dimensions"));
                }
                require_asset(asset, &has_asset)?;
            }
            Content::Pages {
                current,
                total,
                description,
                asset,
            } => {
                budget.label(description)?;
                if *total == 0 || *total > 100_000 || *current == 0 || current > total {
                    return Err(ProtocolError::Invalid("page range"));
                }
                if let Some(asset) = asset {
                    require_asset(asset, &has_asset)?;
                }
            }
            Content::Media {
                description,
                position_ms,
                duration_ms,
                ..
            } => {
                budget.label(description)?;
                if duration_ms.is_some_and(|duration| *position_ms > duration) {
                    return Err(ProtocolError::Invalid("media position"));
                }
            }
        }
        Ok(())
    }
}

fn require_asset(asset: &str, exists: impl Fn(&str) -> bool) -> Result<(), ProtocolError> {
    if !valid_identifier(asset) || !exists(asset) {
        return Err(ProtocolError::Invalid("missing document asset"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Content {
    Metadata {
        summary: String,
        #[serde(default)]
        fields: Vec<Field>,
    },
    Text {
        text: String,
        #[serde(default)]
        spans: Vec<TextSpan>,
    },
    Table {
        columns: Vec<String>,
        rows: Vec<Vec<String>>,
    },
    Tree {
        nodes: Vec<TreeNode>,
    },
    Image {
        asset: String,
        description: String,
        width: u32,
        height: u32,
    },
    Pages {
        current: u32,
        total: u32,
        description: String,
        #[serde(default)]
        asset: Option<String>,
    },
    Media {
        description: String,
        position_ms: u64,
        #[serde(default)]
        duration_ms: Option<u64>,
        playing: bool,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    #[default]
    Normal,
    Information,
    Warning,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presentation {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preferred_height: Option<u16>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Field {
    pub label: String,
    pub value: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextSpan {
    pub start: u32,
    pub end: u32,
    pub role: TextRole,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextRole {
    Keyword,
    String,
    Number,
    Comment,
    Emphasis,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TreeNode {
    #[serde(default)]
    pub parent: Option<u32>,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Action {
    Open,
    OpenWith,
    CopyPath,
    Reload,
    Reopen { viewer: String },
    Navigate { target: NavigationTarget },
}

impl Action {
    pub fn label(&self) -> String {
        match self {
            Self::Open => "Open".into(),
            Self::OpenWith => "Open with…".into(),
            Self::CopyPath => "Copy path".into(),
            Self::Reload => "Reload".into(),
            Self::Reopen { viewer } => format!("Reopen with {viewer}"),
            Self::Navigate {
                target: NavigationTarget::Line { number },
            } => format!("Go to line {number}"),
            Self::Navigate {
                target: NavigationTarget::Page { number },
            } => format!("Go to page {number}"),
            Self::Navigate {
                target: NavigationTarget::Previous,
            } => "Previous".into(),
            Self::Navigate {
                target: NavigationTarget::Next,
            } => "Next".into(),
        }
    }

    pub(super) fn validate(&self) -> Result<(), ProtocolError> {
        match self {
            Self::Reopen { viewer } if !valid_identifier(viewer) => {
                Err(ProtocolError::Invalid("action viewer identifier"))
            }
            Self::Navigate {
                target: NavigationTarget::Line { number: 0 } | NavigationTarget::Page { number: 0 },
            } => Err(ProtocolError::Invalid("navigation index")),
            _ => Ok(()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum NavigationTarget {
    Line { number: u32 },
    Page { number: u32 },
    Previous,
    Next,
}

#[derive(Default)]
struct TextBudget(usize);

impl TextBudget {
    fn text(&mut self, value: &str) -> Result<(), ProtocolError> {
        self.0 = self.0.saturating_add(value.len());
        if self.0 > MAX_DOCUMENT_BYTES {
            return Err(ProtocolError::Limit("document text bytes"));
        }
        if value.contains('\0') {
            return Err(ProtocolError::Invalid("NUL in document text"));
        }
        Ok(())
    }

    fn label(&mut self, value: &str) -> Result<(), ProtocolError> {
        if value.len() > MAX_LABEL {
            return Err(ProtocolError::Limit("document label bytes"));
        }
        self.text(value)
    }
}

#[derive(Default)]
struct PlainText {
    text: String,
    truncated: bool,
}

impl PlainText {
    const TRUNCATED: &str = "\n[Preview truncated]";

    fn push(&mut self, value: &str) {
        if self.truncated {
            return;
        }
        let remaining = MAX_DISPLAY_BYTES - Self::TRUNCATED.len() - self.text.len();
        let mut end = value.len().min(remaining);
        while !value.is_char_boundary(end) {
            end -= 1;
        }
        self.text.push_str(&value[..end]);
        self.truncated = end < value.len();
    }

    fn cells(&mut self, cells: &[String]) {
        for (index, cell) in cells.iter().take(MAX_COLUMNS).enumerate() {
            if index != 0 {
                self.push(" | ");
            }
            self.push(cell);
        }
    }

    fn finish(mut self) -> String {
        if self.truncated {
            self.text.push_str(Self::TRUNCATED);
        }
        self.text
    }
}
