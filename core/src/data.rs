//! Structured document data (MRK-16 / MRK-R4).
//!
//! A `.mrk` document can define named data blocks:
//!
//! - ```` ```markright-data id="name" ```` holds one RFC 8259 JSON value.
//! - ```` ```markright-table id="name" columns="a:string,b:integer" ```` holds
//!   one pipe table whose cells have the declared column types.
//!
//! The core validates each block before it exposes it. A block that is not
//! valid is not exposed; it gets typed [`DataError`]s with source spans and
//! its source is kept unchanged. The document API is read-only: callers get
//! shared references to values built from the source, never to rendered HTML.
//!
//! Prose does not depend on data. The HTML export shows a data block as an
//! ordinary code block, valid or not, and data validation never changes how
//! any other part of the document renders.
//!
//! Limits are in [`DataLimits`]. A host can make them stricter. A block over
//! a limit is rejected with an error; it is never cut.

use crate::diagnostic::{Diagnostic, Severity};
use crate::source::{LineIndex, Span};
use std::fmt;

/// Largest integer magnitude that every host (including JavaScript) holds
/// exactly: 2^53 - 1.
pub const MAX_SAFE_INTEGER: i64 = 9_007_199_254_740_991;

/// Resource limits for data blocks. The defaults are the documented 0.1
/// limits (see `docs/markright-format-0.1.md`, "Structured data").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DataLimits {
    /// Bytes in one block body (the lines between the fences).
    pub max_block_bytes: usize,
    /// Bytes in all data block bodies of one document together.
    pub max_document_bytes: usize,
    /// Data blocks (JSON and table) in one document.
    pub max_blocks: usize,
    /// Nesting depth of JSON arrays and objects. A scalar has depth 0.
    pub max_json_depth: usize,
    /// Data rows in one table (the header and delimiter rows do not count).
    pub max_table_rows: usize,
    /// Columns in one table.
    pub max_table_columns: usize,
    /// Errors reported for one block before validation stops.
    pub max_errors_per_block: usize,
}

impl Default for DataLimits {
    fn default() -> Self {
        DataLimits {
            max_block_bytes: 1024 * 1024,
            max_document_bytes: 8 * 1024 * 1024,
            max_blocks: 256,
            max_json_depth: 64,
            max_table_rows: 10_000,
            max_table_columns: 64,
            max_errors_per_block: 32,
        }
    }
}

// ---------------------------------------------------------------- values

/// A JSON number. The exact source token is kept; conversions are explicit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JsonNumber {
    token: String,
}

impl JsonNumber {
    /// The number exactly as written in the source.
    pub fn as_str(&self) -> &str {
        &self.token
    }
    /// The value when the token is an integer (no fraction or exponent).
    /// Validation already rejected integers outside the safe range.
    pub fn as_i64(&self) -> Option<i64> {
        if self.token.contains(['.', 'e', 'E']) {
            return None;
        }
        self.token.parse().ok()
    }
    /// The nearest `f64`. Validation already rejected non-finite values.
    pub fn as_f64(&self) -> f64 {
        self.token.parse().expect("validated JSON number")
    }
}

/// A validated JSON value. Object members keep their source order; keys are
/// unique (duplicates are rejected).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JsonValue {
    Null,
    Bool(bool),
    Number(JsonNumber),
    String(String),
    Array(Vec<JsonValue>),
    Object(Vec<(String, JsonValue)>),
}

impl JsonValue {
    /// The member value for `key` when this is an object.
    pub fn get(&self, key: &str) -> Option<&JsonValue> {
        match self {
            JsonValue::Object(m) => m.iter().find(|(k, _)| k == key).map(|(_, v)| v),
            _ => None,
        }
    }
    /// The element at `index` when this is an array.
    pub fn index(&self, index: usize) -> Option<&JsonValue> {
        match self {
            JsonValue::Array(a) => a.get(index),
            _ => None,
        }
    }
    pub fn as_str(&self) -> Option<&str> {
        match self {
            JsonValue::String(s) => Some(s),
            _ => None,
        }
    }
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            JsonValue::Number(n) => n.as_i64(),
            _ => None,
        }
    }
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            JsonValue::Bool(b) => Some(*b),
            _ => None,
        }
    }
}

/// A declared table column type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnType {
    /// Any nonempty text. `\|` stands for `|`; other text is kept as written.
    String,
    /// `-?(0|[1-9][0-9]*)` within the safe integer range.
    Integer,
    /// `-?(0|[1-9][0-9]*)(\.[0-9]+)?`, kept as its exact token.
    Decimal,
    /// `true` or `false`.
    Boolean,
}

impl ColumnType {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "string" => ColumnType::String,
            "integer" => ColumnType::Integer,
            "decimal" => ColumnType::Decimal,
            "boolean" => ColumnType::Boolean,
            _ => return None,
        })
    }
    pub fn name(self) -> &'static str {
        match self {
            ColumnType::String => "string",
            ColumnType::Integer => "integer",
            ColumnType::Decimal => "decimal",
            ColumnType::Boolean => "boolean",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub name: String,
    pub ty: ColumnType,
}

/// One typed table cell.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Cell {
    String(String),
    Integer(i64),
    /// The exact decimal token, for example `"12.50"`.
    Decimal(String),
    Boolean(bool),
}

/// A validated typed table.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Table {
    columns: Vec<Column>,
    rows: Vec<Vec<Cell>>,
}

impl Table {
    pub fn columns(&self) -> &[Column] {
        &self.columns
    }
    pub fn rows(&self) -> &[Vec<Cell>] {
        &self.rows
    }
    /// The cell in data row `row` (zero-based) of the column named `column`.
    pub fn cell(&self, row: usize, column: &str) -> Option<&Cell> {
        let c = self.columns.iter().position(|c| c.name == column)?;
        self.rows.get(row)?.get(c)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataValue {
    Json(JsonValue),
    Table(Table),
}

/// A validated named data block.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataBlock {
    /// The source id. It does not depend on the block's position.
    pub id: String,
    /// The whole fenced block, opener to closer.
    pub span: Span,
    /// The body lines between the fences.
    pub content: Span,
    pub value: DataValue,
}

// ---------------------------------------------------------------- errors

/// What is wrong with a data block. Each kind has a stable [`code`](Self::code).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataErrorKind {
    /// The block has no body.
    Empty,
    /// The body is not one RFC 8259 JSON value.
    InvalidJson {
        reason: String,
    },
    /// An object has the same key twice.
    DuplicateKey {
        key: String,
    },
    /// Arrays and objects nest deeper than the limit.
    TooDeep {
        limit: usize,
    },
    /// An integer is outside +/- (2^53 - 1). Write it as a string to keep it exact.
    UnsafeInteger {
        token: String,
    },
    /// A number does not fit in a finite double.
    NumberOutOfRange {
        token: String,
    },
    /// The block body is over the per-block byte limit.
    BlockTooLarge {
        bytes: usize,
        limit: usize,
    },
    /// The document's data blocks together are over the byte limit.
    DocumentDataTooLarge {
        limit: usize,
    },
    /// The document has more data blocks than the limit.
    TooManyBlocks {
        limit: usize,
    },
    /// The `columns` attribute lists the same column twice.
    DuplicateColumn {
        name: String,
    },
    TooManyColumns {
        columns: usize,
        limit: usize,
    },
    TooManyRows {
        limit: usize,
    },
    /// The header row does not list the declared column names in order.
    HeaderMismatch {
        expected: Vec<String>,
    },
    /// The second row is not a delimiter row like `| --- | ---: |`.
    InvalidDelimiterRow,
    /// A row is not `| cell | cell |` with one cell per column.
    RowShape {
        expected: usize,
        found: usize,
    },
    /// A cell is not an unambiguous value of its column type.
    AmbiguousValue {
        column: String,
        ty: ColumnType,
        text: String,
    },
}

impl DataErrorKind {
    /// Stable, machine-readable code.
    pub fn code(&self) -> &'static str {
        match self {
            DataErrorKind::Empty => "data-empty",
            DataErrorKind::InvalidJson { .. } => "data-invalid-json",
            DataErrorKind::DuplicateKey { .. } => "data-duplicate-key",
            DataErrorKind::TooDeep { .. } => "data-too-deep",
            DataErrorKind::UnsafeInteger { .. } => "data-unsafe-integer",
            DataErrorKind::NumberOutOfRange { .. } => "data-number-out-of-range",
            DataErrorKind::BlockTooLarge { .. } => "data-too-large",
            DataErrorKind::DocumentDataTooLarge { .. } => "data-document-too-large",
            DataErrorKind::TooManyBlocks { .. } => "data-too-many-blocks",
            DataErrorKind::DuplicateColumn { .. } => "table-duplicate-column",
            DataErrorKind::TooManyColumns { .. } => "table-too-many-columns",
            DataErrorKind::TooManyRows { .. } => "table-too-many-rows",
            DataErrorKind::HeaderMismatch { .. } => "table-header-mismatch",
            DataErrorKind::InvalidDelimiterRow => "table-invalid-delimiter",
            DataErrorKind::RowShape { .. } => "table-row-shape",
            DataErrorKind::AmbiguousValue { .. } => "table-ambiguous-value",
        }
    }
}

impl fmt::Display for DataErrorKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataErrorKind::Empty => {
                write!(f, "The data block is empty. Add one JSON value or a table")
            }
            DataErrorKind::InvalidJson { reason } => {
                write!(f, "The data block is not valid JSON: {reason}")
            }
            DataErrorKind::DuplicateKey { key } => write!(
                f,
                "The JSON object has the key `{key}` more than once. Keys must be unique"
            ),
            DataErrorKind::TooDeep { limit } => write!(
                f,
                "The JSON nests arrays and objects more than {limit} levels deep"
            ),
            DataErrorKind::UnsafeInteger { token } => write!(
                f,
                "The integer {token} is too large to keep exactly. Write it as a JSON string, \
                 for example \"{token}\""
            ),
            DataErrorKind::NumberOutOfRange { token } => {
                write!(f, "The number {token} is out of range")
            }
            DataErrorKind::BlockTooLarge { bytes, limit } => write!(
                f,
                "The data block is {bytes} bytes, over the {limit}-byte limit for one block"
            ),
            DataErrorKind::DocumentDataTooLarge { limit } => write!(
                f,
                "The data blocks in this document are over the {limit}-byte limit together. \
                 This block and the data blocks after it are not used"
            ),
            DataErrorKind::TooManyBlocks { limit } => write!(
                f,
                "This document has more than {limit} data blocks. This block is not used"
            ),
            DataErrorKind::DuplicateColumn { name } => {
                write!(f, "The column `{name}` is declared more than once")
            }
            DataErrorKind::TooManyColumns { columns, limit } => write!(
                f,
                "The table declares {columns} columns, over the limit of {limit}"
            ),
            DataErrorKind::TooManyRows { limit } => {
                write!(f, "The table has more than {limit} data rows")
            }
            DataErrorKind::HeaderMismatch { expected } => write!(
                f,
                "The header row must be `| {} |`, the declared column names in order",
                expected.join(" | ")
            ),
            DataErrorKind::InvalidDelimiterRow => write!(
                f,
                "The second row must be a delimiter row such as `| --- | ---: |`"
            ),
            DataErrorKind::RowShape { expected, found } => write!(
                f,
                "The row must start and end with `|` and have {expected} cells, but it has {found}"
            ),
            DataErrorKind::AmbiguousValue { column, ty, text } => {
                let hint = match ty {
                    ColumnType::String => "use nonempty text",
                    ColumnType::Integer => {
                        "use digits with an optional leading `-`, such as 42 or -7"
                    }
                    ColumnType::Decimal => {
                        "use digits with an optional `-` and fraction, such as 12.50"
                    }
                    ColumnType::Boolean => "use `true` or `false`",
                };
                write!(
                    f,
                    "The {} cell `{text}` in column `{column}` is not an unambiguous value: {hint}",
                    ty.name()
                )
            }
        }
    }
}

/// A typed validation error at a source location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DataError {
    /// The id of the block that has the error.
    pub block_id: String,
    pub kind: DataErrorKind,
    pub span: Span,
}

impl DataError {
    pub fn code(&self) -> &'static str {
        self.kind.code()
    }
    pub(crate) fn diagnostic(&self) -> Diagnostic {
        Diagnostic {
            code: self.code(),
            severity: Severity::Error,
            message: format!(
                "{}. The block `{}` is kept as code and its data is not used.",
                self.kind, self.block_id
            ),
            span: self.span,
        }
    }
}

impl fmt::Display for DataError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "line {}: [{}] {}",
            self.span.line,
            self.code(),
            self.kind
        )
    }
}

/// Why a lookup through the document API did not return data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DataLookupError {
    /// The document is ordinary Markdown (or its marker turned extensions
    /// off), so it has no data blocks.
    ExtensionsOff,
    NotFound {
        id: String,
    },
    /// More than one definition uses the id. Neither is used.
    Duplicate {
        id: String,
        spans: Vec<Span>,
    },
    /// The id names a script or snippet, not data.
    NotData {
        id: String,
    },
    /// The block exists but did not validate.
    Invalid {
        id: String,
        errors: Vec<DataError>,
    },
    /// The block is JSON but a table was asked for, or the reverse.
    WrongType {
        id: String,
        expected: &'static str,
    },
}

impl fmt::Display for DataLookupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DataLookupError::ExtensionsOff => {
                write!(
                    f,
                    "This document does not use Markright extensions, so it has no data blocks."
                )
            }
            DataLookupError::NotFound { id } => write!(f, "No data block has the id `{id}`."),
            DataLookupError::Duplicate { id, .. } => {
                write!(
                    f,
                    "The id `{id}` is defined more than once, so it cannot be used."
                )
            }
            DataLookupError::NotData { id } => write!(f, "`{id}` is not a data block."),
            DataLookupError::Invalid { id, errors } => write!(
                f,
                "The data block `{id}` is not valid ({} errors).",
                errors.len()
            ),
            DataLookupError::WrongType { id, expected } => {
                write!(f, "The data block `{id}` is not a {expected}.")
            }
        }
    }
}

impl std::error::Error for DataLookupError {}

// ------------------------------------------------------------ validation

/// What to validate: a recognized data or table fence and its body range.
pub(crate) enum BlockSpec<'a> {
    Json,
    Table(&'a [Column]),
}

pub(crate) struct Validator<'s> {
    source: &'s str,
    index: &'s LineIndex,
    limits: DataLimits,
    blocks: usize,
    bytes: usize,
    pub blocks_out: Vec<DataBlock>,
    pub errors: Vec<DataError>,
}

impl<'s> Validator<'s> {
    pub fn new(source: &'s str, index: &'s LineIndex, limits: DataLimits) -> Self {
        Validator {
            source,
            index,
            limits,
            blocks: 0,
            bytes: 0,
            blocks_out: vec![],
            errors: vec![],
        }
    }

    fn span(&self, s: usize, e: usize) -> Span {
        self.index.span(self.source, s, e)
    }

    /// Validate one block. `span` is the whole fence; `content` the body.
    pub fn block(
        &mut self,
        id: &str,
        spec: BlockSpec<'_>,
        span: (usize, usize),
        content: (usize, usize),
    ) {
        let err = |kind, s: usize, e: usize, v: &Self| DataError {
            block_id: id.to_owned(),
            kind,
            span: v.span(s, e),
        };
        self.blocks += 1;
        let len = content.1 - content.0;
        if self.blocks > self.limits.max_blocks {
            let e = err(
                DataErrorKind::TooManyBlocks {
                    limit: self.limits.max_blocks,
                },
                span.0,
                span.1,
                self,
            );
            self.errors.push(e);
            return;
        }
        if len > self.limits.max_block_bytes {
            let e = err(
                DataErrorKind::BlockTooLarge {
                    bytes: len,
                    limit: self.limits.max_block_bytes,
                },
                span.0,
                span.1,
                self,
            );
            self.errors.push(e);
            return;
        }
        self.bytes = self.bytes.saturating_add(len);
        if self.bytes > self.limits.max_document_bytes {
            let e = err(
                DataErrorKind::DocumentDataTooLarge {
                    limit: self.limits.max_document_bytes,
                },
                span.0,
                span.1,
                self,
            );
            self.errors.push(e);
            return;
        }
        let body = &self.source[content.0..content.1];
        if body.trim_matches([' ', '\t', '\n', '\r']).is_empty() {
            let e = err(DataErrorKind::Empty, span.0, span.1, self);
            self.errors.push(e);
            return;
        }
        let result = match spec {
            BlockSpec::Json => JsonParser::new(body, content.0, self.limits.max_json_depth)
                .document()
                .map(DataValue::Json)
                .map_err(|(kind, s, e)| vec![(kind, s, e)]),
            BlockSpec::Table(columns) => {
                parse_table(self.source, content, columns, &self.limits).map(DataValue::Table)
            }
        };
        match result {
            Ok(value) => {
                let block = DataBlock {
                    id: id.to_owned(),
                    span: self.span(span.0, span.1),
                    content: self.span(content.0, content.1),
                    value,
                };
                self.blocks_out.push(block);
            }
            Err(list) => {
                for (kind, s, e) in list {
                    let e = err(kind, s, e, self);
                    self.errors.push(e);
                }
            }
        }
    }
}

type Located = (DataErrorKind, usize, usize);

// ------------------------------------------------------------------ JSON

struct JsonParser<'a> {
    text: &'a str,
    bytes: &'a [u8],
    pos: usize,
    base: usize,
    max_depth: usize,
}

impl<'a> JsonParser<'a> {
    fn new(text: &'a str, base: usize, max_depth: usize) -> Self {
        JsonParser {
            text,
            bytes: text.as_bytes(),
            pos: 0,
            base,
            max_depth,
        }
    }

    /// Error at `[s, e)` (relative), widened to whole scalars.
    fn at(&self, kind: DataErrorKind, s: usize, e: usize) -> Located {
        let mut s = s.min(self.text.len());
        let mut e = e.max(s).min(self.text.len());
        while !self.text.is_char_boundary(s) {
            s -= 1;
        }
        while !self.text.is_char_boundary(e) {
            e += 1;
        }
        (kind, self.base + s, self.base + e)
    }

    fn invalid(&self, reason: &str) -> Located {
        let e = self.pos + usize::from(self.pos < self.bytes.len());
        self.at(
            DataErrorKind::InvalidJson {
                reason: reason.into(),
            },
            self.pos,
            e,
        )
    }

    fn ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.bytes.get(self.pos) {
            self.pos += 1;
        }
    }

    fn document(mut self) -> Result<JsonValue, Located> {
        self.ws();
        let v = self.value(0)?;
        self.ws();
        if self.pos < self.bytes.len() {
            return Err(self.invalid("unexpected text after the JSON value"));
        }
        Ok(v)
    }

    fn value(&mut self, depth: usize) -> Result<JsonValue, Located> {
        match self.bytes.get(self.pos) {
            None => Err(self.invalid("the value ends early")),
            Some(b'{') => self.object(depth + 1),
            Some(b'[') => self.array(depth + 1),
            Some(b'"') => self.string().map(|(s, _, _)| JsonValue::String(s)),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => {
                for (word, v) in [
                    ("true", JsonValue::Bool(true)),
                    ("false", JsonValue::Bool(false)),
                    ("null", JsonValue::Null),
                ] {
                    if self.text[self.pos..].starts_with(word) {
                        self.pos += word.len();
                        return Ok(v);
                    }
                }
                Err(self.invalid(
                    "expected a value (object, array, string, number, true, false or null)",
                ))
            }
        }
    }

    fn enter(&self, depth: usize) -> Result<(), Located> {
        if depth > self.max_depth {
            return Err(self.at(
                DataErrorKind::TooDeep {
                    limit: self.max_depth,
                },
                self.pos,
                self.pos + 1,
            ));
        }
        Ok(())
    }

    fn array(&mut self, depth: usize) -> Result<JsonValue, Located> {
        self.enter(depth)?;
        self.pos += 1;
        let mut items = vec![];
        self.ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            self.ws();
            items.push(self.value(depth)?);
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(JsonValue::Array(items));
                }
                _ => return Err(self.invalid("expected `,` or `]` in the array")),
            }
        }
    }

    fn object(&mut self, depth: usize) -> Result<JsonValue, Located> {
        self.enter(depth)?;
        self.pos += 1;
        let mut members: Vec<(String, JsonValue)> = vec![];
        self.ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(members));
        }
        loop {
            self.ws();
            if self.bytes.get(self.pos) != Some(&b'"') {
                return Err(self.invalid("expected a string key in the object"));
            }
            let (key, ks, ke) = self.string()?;
            if members.iter().any(|(k, _)| *k == key) {
                return Err(self.at(DataErrorKind::DuplicateKey { key }, ks, ke));
            }
            self.ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err(self.invalid("expected `:` after the object key"));
            }
            self.pos += 1;
            self.ws();
            let v = self.value(depth)?;
            members.push((key, v));
            self.ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(JsonValue::Object(members));
                }
                _ => return Err(self.invalid("expected `,` or `}` in the object")),
            }
        }
    }

    fn hex4(&mut self) -> Result<u32, Located> {
        let h = self
            .text
            .get(self.pos..self.pos + 4)
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(h) = h else {
            return Err(self.invalid("`\\u` needs four hex digits"));
        };
        self.pos += 4;
        Ok(u32::from_str_radix(h, 16).expect("hex digits"))
    }

    /// A string and its relative source range (quotes included).
    fn string(&mut self) -> Result<(String, usize, usize), Located> {
        let start = self.pos;
        self.pos += 1;
        let mut out = String::new();
        loop {
            let Some(&b) = self.bytes.get(self.pos) else {
                self.pos = start;
                return Err(self.invalid("the string has no closing quote"));
            };
            match b {
                b'"' => {
                    self.pos += 1;
                    return Ok((out, start, self.pos));
                }
                b'\\' => {
                    let esc = self.pos;
                    self.pos += 1;
                    let c = match self.bytes.get(self.pos) {
                        Some(b'"') => '"',
                        Some(b'\\') => '\\',
                        Some(b'/') => '/',
                        Some(b'b') => '\u{8}',
                        Some(b'f') => '\u{c}',
                        Some(b'n') => '\n',
                        Some(b'r') => '\r',
                        Some(b't') => '\t',
                        Some(b'u') => {
                            self.pos += 1;
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) {
                                if !self.text[self.pos..].starts_with("\\u") {
                                    self.pos = esc;
                                    return Err(self.invalid(
                                        "a high surrogate escape needs a low surrogate after it",
                                    ));
                                }
                                self.pos += 2;
                                let lo = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&lo) {
                                    self.pos = esc;
                                    return Err(self.invalid(
                                        "a high surrogate escape needs a low surrogate after it",
                                    ));
                                }
                                0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                            } else if (0xDC00..0xE000).contains(&hi) {
                                self.pos = esc;
                                return Err(self.invalid(
                                    "a low surrogate escape has no high surrogate before it",
                                ));
                            } else {
                                hi
                            };
                            out.push(char::from_u32(code).expect("valid scalar"));
                            continue;
                        }
                        _ => {
                            self.pos = esc;
                            return Err(self.invalid("unknown escape in the string"));
                        }
                    };
                    out.push(c);
                    self.pos += 1;
                }
                0x00..=0x1F => {
                    return Err(self.invalid("control characters must be escaped in a string"));
                }
                _ => {
                    let c = self.text[self.pos..].chars().next().expect("in bounds");
                    out.push(c);
                    self.pos += c.len_utf8();
                }
            }
        }
    }

    fn digits(&mut self) -> usize {
        let s = self.pos;
        while self.bytes.get(self.pos).is_some_and(u8::is_ascii_digit) {
            self.pos += 1;
        }
        self.pos - s
    }

    fn number(&mut self) -> Result<JsonValue, Located> {
        let start = self.pos;
        if self.bytes[self.pos] == b'-' {
            self.pos += 1;
        }
        let int_start = self.pos;
        match self.digits() {
            0 => return Err(self.invalid("expected a digit")),
            n if n > 1 && self.bytes[int_start] == b'0' => {
                self.pos = int_start;
                return Err(self.invalid("numbers cannot have leading zeros"));
            }
            _ => {}
        }
        let mut integer = true;
        if self.bytes.get(self.pos) == Some(&b'.') {
            integer = false;
            self.pos += 1;
            if self.digits() == 0 {
                return Err(self.invalid("expected a digit after the decimal point"));
            }
        }
        if let Some(b'e' | b'E') = self.bytes.get(self.pos) {
            integer = false;
            self.pos += 1;
            if let Some(b'+' | b'-') = self.bytes.get(self.pos) {
                self.pos += 1;
            }
            if self.digits() == 0 {
                return Err(self.invalid("expected a digit in the exponent"));
            }
        }
        let token = &self.text[start..self.pos];
        if integer {
            let safe = token
                .parse::<i64>()
                .is_ok_and(|n| n.abs() <= MAX_SAFE_INTEGER);
            if !safe {
                return Err(self.at(
                    DataErrorKind::UnsafeInteger {
                        token: token.into(),
                    },
                    start,
                    self.pos,
                ));
            }
        } else if !token.parse::<f64>().is_ok_and(f64::is_finite) {
            return Err(self.at(
                DataErrorKind::NumberOutOfRange {
                    token: token.into(),
                },
                start,
                self.pos,
            ));
        }
        Ok(JsonValue::Number(JsonNumber {
            token: token.into(),
        }))
    }
}

// ----------------------------------------------------------------- table

/// Parse the `columns` attribute: `name:type` pairs separated by `,`.
/// Returns `None` when the syntax is invalid (an attribute error).
pub(crate) fn parse_columns(list: &str) -> Option<Vec<Column>> {
    list.split(',')
        .map(|pair| {
            let (name, ty) = pair.split_once(':')?;
            let ty = ColumnType::parse(ty)?;
            crate::document::is_identifier(name).then(|| Column {
                name: name.to_owned(),
                ty,
            })
        })
        .collect()
}

/// Split a row into cell ranges (absolute, untrimmed, between unescaped
/// pipes). Returns `None` when the row does not start and end with `|`.
fn split_row(source: &str, start: usize, end: usize) -> Option<Vec<(usize, usize)>> {
    let line = &source[start..end];
    let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
    let trimmed = line.trim_matches([' ', '\t']);
    let (s, e) = (start + lead, start + lead + trimmed.len());
    let b = source.as_bytes();
    if trimmed.len() < 2 || b[s] != b'|' || b[e - 1] != b'|' || escaped(b, s, e - 1) {
        return None;
    }
    let mut cells = vec![];
    let mut cell_start = s + 1;
    for i in s + 1..e {
        if b[i] == b'|' && !escaped(b, s, i) {
            cells.push((cell_start, i));
            cell_start = i + 1;
        }
    }
    Some(cells)
}

/// Whether the byte at `i` is preceded by an odd number of backslashes
/// (looking no further back than `floor`).
fn escaped(b: &[u8], floor: usize, i: usize) -> bool {
    let mut n = 0;
    let mut j = i;
    while j > floor && b[j - 1] == b'\\' {
        n += 1;
        j -= 1;
    }
    n % 2 == 1
}

fn trim_range(source: &str, (s, e): (usize, usize)) -> (usize, usize) {
    let t = &source[s..e];
    let lead = t.len() - t.trim_start_matches([' ', '\t']).len();
    let len = t.trim_matches([' ', '\t']).len();
    (s + lead, s + lead + len)
}

fn is_delimiter(cell: &str) -> bool {
    let c = cell.strip_prefix(':').unwrap_or(cell);
    let c = c.strip_suffix(':').unwrap_or(c);
    !c.is_empty() && c.bytes().all(|b| b == b'-')
}

fn is_int_token(s: &str) -> bool {
    let d = s.strip_prefix('-').unwrap_or(s);
    !d.is_empty() && d.bytes().all(|b| b.is_ascii_digit()) && (d == "0" || !d.starts_with('0'))
}

fn parse_cell(text: &str, ty: ColumnType) -> Option<Cell> {
    let negative_zero = text.starts_with('-') && text[1..].bytes().all(|b| b == b'0' || b == b'.');
    match ty {
        ColumnType::String => (!text.is_empty()).then(|| Cell::String(text.replace("\\|", "|"))),
        ColumnType::Boolean => match text {
            "true" => Some(Cell::Boolean(true)),
            "false" => Some(Cell::Boolean(false)),
            _ => None,
        },
        ColumnType::Integer => {
            if !is_int_token(text) || negative_zero {
                return None;
            }
            text.parse::<i64>()
                .ok()
                .filter(|n| n.abs() <= MAX_SAFE_INTEGER)
                .map(Cell::Integer)
        }
        ColumnType::Decimal => {
            let (int, frac) = match text.split_once('.') {
                Some((i, f)) => (i, Some(f)),
                None => (text, None),
            };
            let ok = is_int_token(int)
                && frac.is_none_or(|f| !f.is_empty() && f.bytes().all(|b| b.is_ascii_digit()))
                && !negative_zero;
            ok.then(|| Cell::Decimal(text.to_owned()))
        }
    }
}

fn parse_table(
    source: &str,
    content: (usize, usize),
    declared: &[Column],
    limits: &DataLimits,
) -> Result<Table, Vec<Located>> {
    let mut errors: Vec<Located> = vec![];
    let columns = declared.to_vec();
    let first_line = (content.0, line_end(source, content.0, content.1));
    if columns.len() > limits.max_table_columns {
        let kind = DataErrorKind::TooManyColumns {
            columns: columns.len(),
            limit: limits.max_table_columns,
        };
        return Err(vec![(kind, first_line.0, first_line.1)]);
    }
    for (i, c) in columns.iter().enumerate() {
        if columns[..i].iter().any(|p| p.name == c.name) {
            let kind = DataErrorKind::DuplicateColumn {
                name: c.name.clone(),
            };
            return Err(vec![(kind, first_line.0, first_line.1)]);
        }
    }
    let mut rows = vec![];
    let mut at = content.0;
    let mut line_no = 0usize;
    while at < content.1 {
        let end = line_end(source, at, content.1);
        let next = next_line(source, end, content.1);
        line_no += 1;
        let push = |errors: &mut Vec<Located>, e: Located| {
            if errors.len() < limits.max_errors_per_block {
                errors.push(e);
            }
        };
        let cells = split_row(source, at, end);
        let found = cells.as_ref().map_or(0, Vec::len);
        let line_span = if end > at {
            (at, end)
        } else {
            (at, next.min(content.1))
        };
        if found != columns.len() {
            push(
                &mut errors,
                (
                    DataErrorKind::RowShape {
                        expected: columns.len(),
                        found,
                    },
                    line_span.0,
                    line_span.1,
                ),
            );
        } else {
            let cells: Vec<(usize, usize)> = cells
                .unwrap()
                .into_iter()
                .map(|r| trim_range(source, r))
                .collect();
            let text = |r: (usize, usize)| &source[r.0..r.1];
            match line_no {
                1 => {
                    if cells.iter().zip(&columns).any(|(r, c)| text(*r) != c.name) {
                        let expected = columns.iter().map(|c| c.name.clone()).collect();
                        push(
                            &mut errors,
                            (DataErrorKind::HeaderMismatch { expected }, at, end),
                        );
                    }
                }
                2 => {
                    if !cells.iter().all(|r| is_delimiter(text(*r))) {
                        push(&mut errors, (DataErrorKind::InvalidDelimiterRow, at, end));
                    }
                }
                _ => {
                    if rows.len() >= limits.max_table_rows {
                        push(
                            &mut errors,
                            (
                                DataErrorKind::TooManyRows {
                                    limit: limits.max_table_rows,
                                },
                                at,
                                end,
                            ),
                        );
                        break;
                    }
                    let mut row = Vec::with_capacity(columns.len());
                    for (r, c) in cells.iter().zip(&columns) {
                        match parse_cell(text(*r), c.ty) {
                            Some(cell) => row.push(cell),
                            None => {
                                let (s, e) = if r.0 == r.1 { (at, end) } else { *r };
                                let kind = DataErrorKind::AmbiguousValue {
                                    column: c.name.clone(),
                                    ty: c.ty,
                                    text: text(*r).to_owned(),
                                };
                                push(&mut errors, (kind, s, e));
                            }
                        }
                    }
                    rows.push(row);
                }
            }
        }
        if errors.len() >= limits.max_errors_per_block {
            break;
        }
        at = next;
    }
    if line_no < 2 && errors.is_empty() {
        let e = line_end(source, content.0, content.1);
        errors.push((DataErrorKind::InvalidDelimiterRow, content.0, e));
    }
    if errors.is_empty() {
        Ok(Table { columns, rows })
    } else {
        Err(errors)
    }
}

/// End of the line starting at `at` (before its line ending), within `limit`.
fn line_end(source: &str, at: usize, limit: usize) -> usize {
    source[at..limit]
        .find(['\n', '\r'])
        .map_or(limit, |p| at + p)
}

/// Start of the line after a line that ends at `end`.
fn next_line(source: &str, end: usize, limit: usize) -> usize {
    let b = source.as_bytes();
    match b.get(end) {
        Some(b'\r') if b.get(end + 1) == Some(&b'\n') && end + 2 <= limit => end + 2,
        Some(b'\r' | b'\n') => end + 1,
        _ => limit,
    }
}

/// Parse one strict JSON document (no trailing text, nesting at most
/// `max_depth`). Used for bundle manifests (MRK-17).
pub(crate) fn parse_json(text: &str, max_depth: usize) -> Result<JsonValue, String> {
    JsonParser::new(text, 0, max_depth)
        .document()
        .map_err(|(kind, s, _)| format!("{kind:?} at byte {s}"))
}
