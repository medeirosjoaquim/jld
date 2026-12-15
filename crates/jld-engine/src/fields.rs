//! Mapping between a JLD schema and the Tantivy schema, plus the tokenizer.
//!
//! Field names in Tantivy:
//!
//! | JLD declaration              | Tantivy field     | Tantivy options |
//! |------------------------------|-------------------|-----------------|
//! | `text = [{path, boost}]`     | `t:<pointer>`     | custom `jld` tokenizer, freqs + positions, fieldnorms |
//! | default schema (no `text`)   | `t:*`             | same, shared by every string leaf |
//! | `keyword = [path]`           | `k:<pointer>`     | `STRING` (raw, exact, no positions) |
//! | `integer = [path]`           | `i:<pointer>`     | `INDEXED \| FAST` i64 |
//! | `datetime = [path]`          | `d:<pointer>`     | `INDEXED \| FAST` i64 (epoch ms) |
//! | `boolean = [path]`           | `b:<pointer>`     | `INDEXED \| FAST` bool |
//! | system                       | `__filegen`       | `STRING` — `"<file_no>:<generation>"` |
//! | system                       | `__fg` `__ln` `__pb` `__po` `__pl` | `FAST` u64 columns |
//! | system                       | `__off`           | `INDEXED \| FAST` u64 — exact-offset term for O(1) `get` |
//!
//! Because user pointers always start with `/` (or are empty), the `__` prefix can never
//! collide with a user field name.

use std::sync::Arc;

use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STRING, Schema as TantivySchema, SchemaBuilder,
    TextFieldIndexing, TextOptions,
};
use tantivy::tokenizer::{LowerCaser, SimpleTokenizer, TextAnalyzer};

/// Name under which the JLD tokenizer is registered.
pub const TOKENIZER_NAME: &str = "jld";

/// Build the JLD text analyzer: Unicode alphanumeric runs, lowercased, no stemming.
pub fn jld_tokenizer() -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(LowerCaser)
        .build()
}

pub const SYS_FILEGEN: &str = "__filegen";
pub const SYS_FG: &str = "__fg";
pub const SYS_OFF: &str = "__off";
pub const SYS_LN: &str = "__ln";
pub const SYS_PB: &str = "__pb";
pub const SYS_PO: &str = "__po";
pub const SYS_PL: &str = "__pl";

pub const DEFAULT_TEXT_FIELD: &str = "t:*";

#[inline]
pub fn text_field_name(pointer: &str) -> String {
    format!("t:{pointer}")
}
#[inline]
pub fn keyword_field_name(pointer: &str) -> String {
    format!("k:{pointer}")
}
#[inline]
pub fn integer_field_name(pointer: &str) -> String {
    format!("i:{pointer}")
}
#[inline]
pub fn datetime_field_name(pointer: &str) -> String {
    format!("d:{pointer}")
}
#[inline]
pub fn boolean_field_name(pointer: &str) -> String {
    format!("b:{pointer}")
}

/// The system columns every record carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SystemFields {
    pub filegen: Field,
    pub fg: Field,
    pub off: Field,
    pub ln: Field,
    pub pb: Field,
    pub po: Field,
    pub pl: Field,
}

/// One text field with its boost and source pointer (`*` for the default shared field).
#[derive(Debug, Clone, PartialEq)]
pub struct TextFieldMapping {
    pub field: Field,
    pub boost: f32,
    pub pointer: String,
}

/// Fully resolved Tantivy fields for one JLD schema.
#[derive(Debug, Clone)]
pub struct FieldMap {
    pub text: Vec<TextFieldMapping>,
    pub keyword: Vec<(Field, String)>,
    pub integer: Vec<(Field, String)>,
    pub datetime: Vec<(Field, String)>,
    pub boolean: Vec<(Field, String)>,
    pub sys: SystemFields,
}

impl FieldMap {
    pub fn keyword_field(&self, pointer: &str) -> Option<Field> {
        self.keyword
            .iter()
            .find(|(_, p)| p == pointer)
            .map(|(f, _)| *f)
    }
    pub fn integer_field(&self, pointer: &str) -> Option<Field> {
        self.integer
            .iter()
            .find(|(_, p)| p == pointer)
            .map(|(f, _)| *f)
    }
    pub fn datetime_field(&self, pointer: &str) -> Option<Field> {
        self.datetime
            .iter()
            .find(|(_, p)| p == pointer)
            .map(|(f, _)| *f)
    }
    pub fn boolean_field(&self, pointer: &str) -> Option<Field> {
        self.boolean
            .iter()
            .find(|(_, p)| p == pointer)
            .map(|(f, _)| *f)
    }
}

/// Build the Tantivy schema and field map for a JLD schema.
pub fn build_tantivy_schema(schema: &jld_core::schema::Schema) -> (TantivySchema, Arc<FieldMap>) {
    let mut b = SchemaBuilder::new();
    let indexing = TextFieldIndexing::default()
        .set_tokenizer(TOKENIZER_NAME)
        .set_index_option(IndexRecordOption::WithFreqsAndPositions)
        .set_fieldnorms(true);
    let text_opts = TextOptions::default().set_indexing_options(indexing);

    let mut text = Vec::new();
    if schema.is_default() {
        let field = b.add_text_field(DEFAULT_TEXT_FIELD, text_opts.clone());
        text.push(TextFieldMapping {
            field,
            boost: 1.0,
            pointer: "*".to_string(),
        });
    } else {
        for tf in schema.text_fields() {
            let field = b.add_text_field(&text_field_name(&tf.path), text_opts.clone());
            text.push(TextFieldMapping {
                field,
                boost: tf.boost,
                pointer: tf.path.clone(),
            });
        }
    }

    let mut keyword = Vec::new();
    for p in &schema.keyword {
        let field = b.add_text_field(&keyword_field_name(p), STRING.clone());
        keyword.push((field, p.clone()));
    }
    let mut integer = Vec::new();
    for p in &schema.integer {
        let field = b.add_i64_field(&integer_field_name(p), INDEXED | FAST);
        integer.push((field, p.clone()));
    }
    let mut datetime = Vec::new();
    for p in &schema.datetime {
        let field = b.add_i64_field(&datetime_field_name(p), INDEXED | FAST);
        datetime.push((field, p.clone()));
    }
    let mut boolean = Vec::new();
    for p in &schema.boolean {
        let field = b.add_bool_field(&boolean_field_name(p), INDEXED | FAST);
        boolean.push((field, p.clone()));
    }

    let sys = SystemFields {
        filegen: b.add_text_field(SYS_FILEGEN, STRING.clone()),
        fg: b.add_u64_field(SYS_FG, FAST),
        off: b.add_u64_field(SYS_OFF, INDEXED | FAST),
        ln: b.add_u64_field(SYS_LN, FAST),
        pb: b.add_u64_field(SYS_PB, FAST),
        po: b.add_u64_field(SYS_PO, FAST),
        pl: b.add_u64_field(SYS_PL, FAST),
    };
    let tschema = b.build();
    (
        tschema,
        Arc::new(FieldMap {
            text,
            keyword,
            integer,
            datetime,
            boolean,
            sys,
        }),
    )
}

/// Encode `(file_no, generation)` into the `__fg` column value.
#[inline]
pub fn pack_fg(file_no: u32, generation: u32) -> u64 {
    ((file_no as u64) << 32) | generation as u64
}

#[inline]
pub fn unpack_fg(v: u64) -> (u32, u32) {
    ((v >> 32) as u32, v as u32)
}

/// The `__filegen` term for a file generation.
#[inline]
pub fn filegen_term_text(file_no: u32, generation: u32) -> String {
    format!("{file_no}:{generation}")
}

/// Register the JLD tokenizer on an index (needed before writing).
pub fn register_tokenizer(index: &tantivy::Index) {
    index.tokenizers().register(TOKENIZER_NAME, jld_tokenizer());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokenizer_splits_and_lowercases() {
        let mut tok = jld_tokenizer();
        let mut ts = tok.token_stream("Hello, Multi-agent 世界! 2026.4.10");
        let toks: Vec<(String, usize, usize)> = std::iter::from_fn(|| {
            ts.advance().then(|| {
                (
                    ts.token().text.clone(),
                    ts.token().offset_from,
                    ts.token().offset_to,
                )
            })
        })
        .collect();
        assert_eq!(
            toks.iter().map(|t| t.0.as_str()).collect::<Vec<_>>(),
            vec!["hello", "multi", "agent", "世界", "2026", "4", "10"]
        );
    }

    #[test]
    fn schema_maps_fields() {
        let s = jld_core::schema::Schema::from_toml(
            "text = [{ path = \"/m\", boost = 2.5 }]\nkeyword = [\"/k\"]\ninteger = [\"/n\"]\nboolean = [\"/b\"]",
        )
        .unwrap();
        let (ts, fm) = build_tantivy_schema(&s);
        assert_eq!(ts.get_field("t:/m").unwrap(), fm.text[0].field);
        assert_eq!(fm.text[0].boost, 2.5);
        assert!(ts.get_field("t:*").is_err());
        assert_eq!(
            ts.get_field("k:/k").unwrap(),
            fm.keyword_field("/k").unwrap()
        );
        assert_eq!(
            ts.get_field("i:/n").unwrap(),
            fm.integer_field("/n").unwrap()
        );
        assert_eq!(
            ts.get_field("b:/b").unwrap(),
            fm.boolean_field("/b").unwrap()
        );
        assert!(ts.get_field("__filegen").is_ok());
        assert!(ts.get_field("__fg").is_ok());
    }

    #[test]
    fn default_schema_uses_shared_field() {
        let (ts, fm) = build_tantivy_schema(&jld_core::schema::Schema::default_schema());
        assert_eq!(fm.text.len(), 1);
        assert_eq!(fm.text[0].pointer, "*");
        assert!(ts.get_field("t:*").is_ok());
    }

    #[test]
    fn fg_packing() {
        assert_eq!(pack_fg(7, 3), 0x7_0000_0003);
        assert_eq!(unpack_fg(pack_fg(7, 3)), (7, 3));
        assert_eq!(filegen_term_text(7, 3), "7:3");
    }
}
