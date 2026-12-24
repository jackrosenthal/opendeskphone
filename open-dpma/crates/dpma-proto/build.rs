//! With the `config` feature: generates the message types of
//! `proto/opendeskphone/config/v1/` with buffa-codegen, and the
//! `config::Fields` impls (layer overlay and setting paths) of the
//! messages that `Config` reaches, from the same descriptors.  With the
//! `server` feature: also the types of `proto/opendeskphone/dpma/v1/`, and
//! their descriptors for reading the text format, and the types of
//! `proto/opendeskphone/ota/v1/`.

fn main() {
    #[cfg(feature = "config")]
    config::generate();
}

#[cfg(feature = "config")]
mod config {
    use std::env;
    use std::fmt::Write as _;
    use std::fs;
    use std::path::PathBuf;

    use buffa::Message as _;
    use buffa_codegen::generated::descriptor::FileDescriptorSet;
    use protox::prost_reflect::{
        DescriptorPool, ExtensionDescriptor, FieldDescriptor, Kind, MessageDescriptor, Value,
    };

    const PACKAGE: &str = "opendeskphone.config.v1";
    // Compiled for its option, which the generated code does not use.
    const OPTIONS: &str = "opendeskphone/config/v1/options.proto";
    const FILES: [&str; 3] = [
        "opendeskphone/config/v1/config.proto",
        "opendeskphone/config/v1/phone.proto",
        "opendeskphone/config/v1/contacts.proto",
    ];
    // Open DPMA's configuration, which refers to the types of `FILES`.
    #[cfg(feature = "server")]
    const SERVER: &str = "opendeskphone/dpma/v1/server.proto";
    // The manifest of a firmware file.
    #[cfg(feature = "server")]
    const OTA: &str = "opendeskphone/ota/v1/ota.proto";

    pub fn generate() {
        let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let out = PathBuf::from(env::var("OUT_DIR").unwrap());
        let root = manifest.join("proto");
        #[allow(unused_mut)]
        let mut names: Vec<&str> = FILES.to_vec();
        #[cfg(feature = "server")]
        names.extend([SERVER, OTA]);
        for name in names.iter().chain([&OPTIONS]) {
            println!("cargo:rerun-if-changed={}", root.join(name).display());
        }

        let mut compiler = protox::Compiler::new([&root]).expect("proto include path");
        compiler.include_imports(true);
        for name in &names {
            compiler
                .open_file(name)
                .unwrap_or_else(|e| panic!("compiling {name}: {e}"));
        }
        let bytes = protox::prost::Message::encode_to_vec(&compiler.file_descriptor_set());
        let fds = FileDescriptorSet::decode_from_slice(&bytes).expect("decoding descriptor set");

        let mut config = buffa_codegen::CodeGenConfig::default();
        config.generate_text = true;
        config.generate_views = false;
        config.generate_json = false;
        config.gate_impls_on_crate_features = true;
        config.feature_gate_names.text = "config-text".to_owned();
        config.file_per_package = true;
        let files = buffa_codegen::generate(&fds.file, &FILES.map(str::to_owned), &config)
            .expect("buffa-codegen");
        for f in files {
            fs::write(out.join(&f.name), f.content).expect("writing generated code");
        }
        #[cfg(feature = "server")]
        {
            config.extern_paths = vec![(format!(".{PACKAGE}"), "crate::config".to_owned())];
            let files =
                buffa_codegen::generate(&fds.file, &[SERVER, OTA].map(str::to_owned), &config)
                    .expect("buffa-codegen");
            for f in files {
                fs::write(out.join(&f.name), f.content).expect("writing generated code");
            }
            fs::write(out.join("server_descriptors.bin"), &bytes).expect("writing descriptor set");
        }

        let pool = compiler.descriptor_pool();
        let fields = Generator::new(&pool).run();
        fs::write(out.join("config_fields.rs"), fields).expect("writing generated code");
    }

    /// How a field of a message that `Config` reaches takes part in the
    /// overlay and in setting paths.
    enum Shape {
        Leaf,
        Message,
        /// A list of messages replaced whole.
        List,
        /// A list of scalars, one setting.
        Values,
        /// A list merged item by item on the item's key field: the repeated
        /// field, the key, and the field that removes an item.
        Keyed(FieldDescriptor, FieldDescriptor, FieldDescriptor),
    }

    struct Generator<'a> {
        pool: &'a DescriptorPool,
        key: ExtensionDescriptor,
        remove: ExtensionDescriptor,
        done: Vec<String>,
        todo: Vec<(MessageDescriptor, Option<FieldDescriptor>)>,
        code: String,
    }

    impl<'a> Generator<'a> {
        fn new(pool: &'a DescriptorPool) -> Self {
            let key = pool
                .get_extension_by_name(&format!("{PACKAGE}.key"))
                .expect("the key option");
            let remove = pool
                .get_extension_by_name(&format!("{PACKAGE}.remove"))
                .expect("the remove option");
            Generator {
                pool,
                key,
                remove,
                done: Vec::new(),
                todo: Vec::new(),
                code: String::new(),
            }
        }

        fn run(mut self) -> String {
            let config = self
                .pool
                .get_message_by_name(&format!("{PACKAGE}.Config"))
                .expect("Config");
            self.todo.push((config, None));
            while let Some((m, key)) = self.todo.pop() {
                if self.done.contains(&m.full_name().to_owned()) {
                    continue;
                }
                self.done.push(m.full_name().to_owned());
                self.message(&m, key.as_ref());
            }
            self.code
        }

        fn has_option(f: &FieldDescriptor, option: &ExtensionDescriptor) -> bool {
            matches!(
                f.options().get_extension(option).as_ref(),
                Value::Bool(true)
            )
        }

        fn shape(&mut self, m: &MessageDescriptor, f: &FieldDescriptor) -> Shape {
            let what = format!("{}.{}", m.full_name(), f.name());
            assert!(
                f.containing_oneof().is_none_or(|o| o.is_synthetic()),
                "{what}: a oneof cannot be overlaid"
            );
            assert!(!f.is_map(), "{what}: a map cannot be overlaid");
            assert!(
                !f.is_list(),
                "{what}: a list is a message whose only field is the repeated one"
            );
            let Kind::Message(sub) = f.kind() else {
                assert!(f.supports_presence(), "{what}: a scalar must be optional");
                leaf_type(f);
                return Shape::Leaf;
            };
            assert!(
                sub.parent_message().is_none(),
                "{what}: messages are top-level"
            );
            let items = sub.fields().collect::<Vec<_>>();
            if items.len() == 1 && items[0].is_list() {
                let items = items[0].clone();
                let Kind::Message(item) = items.kind() else {
                    let done = format!("list {}", sub.full_name());
                    if !self.done.contains(&done) {
                        self.done.push(done);
                        self.value_list(&sub, &items);
                    }
                    return Shape::Values;
                };
                let keys: Vec<_> = item
                    .fields()
                    .filter(|f| Self::has_option(f, &self.key))
                    .collect();
                let removes: Vec<_> = item
                    .fields()
                    .filter(|f| Self::has_option(f, &self.remove))
                    .collect();
                match keys.as_slice() {
                    [] => {
                        assert!(removes.is_empty(), "{what}: only a keyed item is removed");
                        Shape::List
                    }
                    [key] => {
                        assert!(
                            key.supports_presence() && !matches!(key.kind(), Kind::Message(_)),
                            "{what}: a key is an optional scalar"
                        );
                        let [remove] = removes.as_slice() else {
                            panic!("{what}: a keyed item has one remove field");
                        };
                        assert!(
                            remove.supports_presence() && matches!(remove.kind(), Kind::Bool),
                            "{what}: a remove field is an optional bool"
                        );
                        let done = format!("list {}", sub.full_name());
                        if !self.done.contains(&done) {
                            self.done.push(done);
                            self.keyed_list(&sub, &items, key);
                        }
                        self.todo.push((item, Some(key.clone())));
                        Shape::Keyed(items, key.clone(), remove.clone())
                    }
                    _ => panic!("{what}: an item has one key"),
                }
            } else {
                self.todo.push((sub, None));
                Shape::Message
            }
        }

        fn message(&mut self, m: &MessageDescriptor, key: Option<&FieldDescriptor>) {
            let fields: Vec<_> = m
                .fields()
                .filter(|f| Some(f) != key)
                .map(|f| {
                    let shape = self.shape(m, &f);
                    (f, shape)
                })
                .collect();
            let name = m.name();
            let mut overlay = String::new();
            let mut names = String::new();
            let mut get = String::new();
            let mut get_mut = String::new();
            for (i, (f, shape)) in fields.iter().enumerate() {
                let field = rust_ident(f.name());
                write!(names, "{:?}, ", f.name()).unwrap();
                let (overlay_line, variant) = match shape {
                    Shape::Leaf => (
                        format!(
                            "if upper.{field}.is_some() {{ self.{field}.clone_from(&upper.{field}); }}"
                        ),
                        "Value",
                    ),
                    Shape::Message => (
                        format!(
                            "if let Some(u) = upper.{field}.as_option() {{ Fields::overlay(self.{field}.get_or_insert_default(), u); }}"
                        ),
                        "Message",
                    ),
                    Shape::List | Shape::Values => (
                        format!(
                            "if upper.{field}.is_set() {{ self.{field}.clone_from(&upper.{field}); }}"
                        ),
                        if matches!(shape, Shape::List) { "List" } else { "Value" },
                    ),
                    Shape::Keyed(items, key, remove) => {
                        let items = rust_ident(items.name());
                        let key = rust_ident(key.name());
                        let remove = rust_ident(remove.name());
                        (
                            format!(
                                "if let Some(u) = upper.{field}.as_option() {{ keyed_overlay(&mut self.{field}.get_or_insert_default().{items}, &u.{items}, |i| i.{key}.as_ref(), |i| i.{remove} == Some(true)); }}"
                            ),
                            "Keyed",
                        )
                    }
                };
                w(&mut overlay, overlay_line);
                w(&mut get, format!("{i} => Ref::{variant}(&self.{field}),"));
                w(
                    &mut get_mut,
                    format!("{i} => Mut::{variant}(&mut self.{field}),"),
                );
            }
            write!(
                self.code,
                "impl Fields for {name} {{\n\
                 fn overlay(&mut self, upper: &Self) {{\n{overlay}}}\n\
                 fn names(&self) -> &'static [&'static str] {{ &[{names}] }}\n\
                 fn field(&self, i: usize) -> Ref<'_> {{\n\
                 match i {{\n{get}_ => unreachable!(),\n}}\n}}\n\
                 fn field_mut(&mut self, i: usize) -> Mut<'_> {{\n\
                 match i {{\n{get_mut}_ => unreachable!(),\n}}\n}}\n\
                 }}\n"
            )
            .unwrap();
        }

        /// The `ValueList` impl of a list of scalars' message.
        fn value_list(&mut self, list: &MessageDescriptor, items: &FieldDescriptor) {
            let item = leaf_type(items);
            let (list, items) = (list.name(), rust_ident(items.name()));
            write!(
                self.code,
                "impl ValueList for {list} {{\n\
                 type Item = {item};\n\
                 fn items(&self) -> &Vec<{item}> {{ &self.{items} }}\n\
                 fn items_mut(&mut self) -> &mut Vec<{item}> {{ &mut self.{items} }}\n\
                 }}\n"
            )
            .unwrap();
        }

        /// The `KeyedList` impl of a keyed list's message.
        fn keyed_list(
            &mut self,
            list: &MessageDescriptor,
            items: &FieldDescriptor,
            key: &FieldDescriptor,
        ) {
            let Kind::Message(item) = items.kind() else {
                unreachable!()
            };
            let key_type = leaf_type(key);
            let (list, item, items, key) = (
                list.name(),
                item.name(),
                rust_ident(items.name()),
                rust_ident(key.name()),
            );
            write!(
                self.code,
                "impl KeyedList for {list} {{\n\
                 type Item = {item};\n\
                 type Key = {key_type};\n\
                 fn items(&self) -> &Vec<{item}> {{ &self.{items} }}\n\
                 fn items_mut(&mut self) -> &mut Vec<{item}> {{ &mut self.{items} }}\n\
                 fn key(item: &{item}) -> Option<&{key_type}> {{ item.{key}.as_ref() }}\n\
                 fn set_key(item: &mut {item}, key: {key_type}) {{ item.{key} = Some(key); }}\n\
                 }}\n"
            )
            .unwrap();
        }
    }

    /// The Rust type of a scalar field's value.
    fn leaf_type(f: &FieldDescriptor) -> String {
        match f.kind() {
            Kind::Bool => "bool".to_owned(),
            Kind::Uint32 => "u32".to_owned(),
            Kind::Int32 => "i32".to_owned(),
            Kind::Uint64 => "u64".to_owned(),
            Kind::Int64 => "i64".to_owned(),
            Kind::String => "String".to_owned(),
            Kind::Enum(e) => format!("::buffa::EnumValue<{}>", e.name()),
            k => panic!(
                "{}: {k:?} has no text form for setting paths",
                f.full_name()
            ),
        }
    }

    fn w(s: &mut String, line: String) {
        s.push_str(&line);
        s.push('\n');
    }

    fn rust_ident(name: &str) -> String {
        match name {
            "type" | "match" | "mod" | "ref" | "self" | "super" | "crate" | "use" | "fn"
            | "impl" | "trait" | "struct" | "enum" | "loop" | "move" | "static" | "where"
            | "async" | "await" | "dyn" | "box" | "override" | "priv" | "virtual" | "yield"
            | "abstract" | "become" | "do" | "final" | "macro" | "typeof" | "unsized" | "try"
            | "gen" => format!("r#{name}"),
            _ => name.to_owned(),
        }
    }
}
