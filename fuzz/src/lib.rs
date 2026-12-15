use jld_core::schema::Schema;
use std::sync::LazyLock;

pub static SCHEMAS: LazyLock<[Schema; 3]> = LazyLock::new(|| {
    [
        Schema::default_schema(),
        Schema::from_toml(
            r#"
text = [{path="/message"}]
keyword = ["/service"]
integer = ["/status"]
boolean = ["/enabled"]
"#,
        )
        .unwrap(),
        Schema::from_toml(r#"keyword = ["/a~1b/~0", "/tags/0", "/tags"]"#).unwrap(),
    ]
});
