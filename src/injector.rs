use std::collections::HashMap;
use std::path::{Path, PathBuf};

use swc_core::atoms::Wtf8Atom;
use swc_core::ecma::ast::{Expr, ImportDecl, ImportSpecifier, Lit, MemberProp};
use swc_core::ecma::atoms::Atom;
use swc_core::ecma::visit::{VisitMut, VisitMutWith};
use swc_core::plugin::errors::HANDLER;

use crate::generic_names::{Generator, Options};
use crate::windows_paths::{absolutize, plugin_path};
use crate::Config;

/// Returns the full path to the file's directory.
///
/// - swc/loader and swc/jest pass full `filepath`
/// - swc/cli pass relative `filepath`
fn get_dir(mut context: PathBuf, filepath: PathBuf) -> PathBuf {
    if filepath.has_root() {
        return filepath.parent().unwrap().to_path_buf();
    }

    context.push(filepath);

    context.parent().unwrap().to_path_buf()
}

pub struct Injector {
    dir: PathBuf,
    config: Config,

    generator: Generator,
    imports: HashMap<Atom, PathBuf>,
    named_imports: HashMap<Atom, (Atom, PathBuf)>,
}

impl Injector {
    pub fn new(cwd: &str, filepath: &str, config: Config) -> Self {
        let cwd = plugin_path(cwd, Path::new(""));
        let context = if config.root.is_empty() {
            cwd
        } else {
            plugin_path(&config.root, &cwd)
        };

        let dir = get_dir(context.clone(), plugin_path(filepath, &context));

        Self {
            dir,
            config: config.clone(),
            imports: HashMap::new(),
            named_imports: HashMap::new(),
            generator: Generator::new_with_options(
                config.generate_scoped_name.as_str(),
                Options {
                    context,
                    hash_prefix: config.hash_prefix,
                },
            ),
        }
    }

    fn filepath_from_src(&self, src: &Wtf8Atom) -> PathBuf {
        let path_buf = plugin_path(src.as_atom().expect("non-utf8 string"), &self.dir);

        let filepath = absolutize(&path_buf, &self.dir).unwrap();

        if !filepath.has_root() {
            panic!(
                "dir: {}; p: {}; filepath: {}",
                self.dir.to_str().unwrap(),
                path_buf.to_str().unwrap(),
                filepath.to_str().unwrap()
            )
        }

        filepath
    }

    fn new_import(&mut self, local: &Atom, src: &Wtf8Atom) {
        let filepath = self.filepath_from_src(src);

        self.imports.insert(local.clone(), filepath);
    }

    fn new_named_import(&mut self, imported: &Atom, local: &Atom, src: &Wtf8Atom) {
        let filepath = self.filepath_from_src(src);

        self.named_imports
            .insert(local.clone(), (imported.clone(), filepath));
    }

    /// Returns class name from list.
    fn generated_name(&self, module: &Atom, name: &Atom) -> String {
        let filepath = self.imports.get(module).unwrap().to_path_buf();

        self.generator.generate(name.to_string().as_str(), filepath)
    }

    fn generated_name_for_named_import(&self, name: &Atom) -> String {
        let (imported, filepath) = self.named_imports.get(name).unwrap();

        self.generator
            .generate(imported.to_string().as_str(), filepath.to_path_buf())
    }
}

impl VisitMut for Injector {
    fn visit_mut_expr(&mut self, expression: &mut Expr) {
        expression.visit_mut_children_with(self);

        if self.imports.is_empty() && self.named_imports.is_empty() {
            return;
        }

        match expression {
            Expr::Member(member) => {
                if let Expr::Ident(obj) = &*member.obj {
                    // Check variable usage for css modules
                    if !self.imports.contains_key(&obj.sym) {
                        return;
                    }

                    match &member.prop {
                        // styles.title
                        MemberProp::Ident(i) => {
                            let generated_name = self.generated_name(&obj.sym, &i.sym);

                            let exp = Expr::from(generated_name);

                            expression.clone_from(&exp)
                        }

                        MemberProp::Computed(computed) => match &*computed.expr {
                            // styles['Component--disabled']
                            Expr::Lit(Lit::Str(str_lit)) => {
                                let generated_name = self.generated_name(
                                    &obj.sym,
                                    str_lit.value.as_atom().expect("non-utf8 key"),
                                );

                                let exp = Expr::from(generated_name);

                                expression.clone_from(&exp)
                            }

                            // styles[prefix + "title"]
                            _ => HANDLER.with(|handler| {
                                handler
                                    .struct_span_err(
                                        computed.span,
                                        "Computed hit cannot be injected",
                                    )
                                    .emit()
                            }),
                        },

                        _ => {}
                    }
                }
            }

            // import { foo } from "./Component.module.css"
            //
            // className(foo)
            Expr::Ident(ident) => {
                if !self.named_imports.contains_key(&ident.sym) {
                    return;
                }

                let generated_name = self.generated_name_for_named_import(&ident.sym);

                let exp = Expr::from(generated_name);

                expression.clone_from(&exp)
            }
            _ => {}
        }
    }

    fn visit_mut_import_decl(&mut self, n: &mut ImportDecl) {
        n.visit_mut_children_with(self);

        // Check if it's a css modules import

        if !n
            .src
            .value
            .as_str()
            .expect("non-utf8 string")
            .ends_with(self.config.css_modules_suffix.as_str())
            || n.specifiers.is_empty()
        {
            return;
        }

        let src = &n.src.value;

        // Extract variable name and process css modules
        n.specifiers.iter().for_each(|specifier| match specifier {
            // import { foo as bar } from "./Component.module.css"
            ImportSpecifier::Named(named) => self.new_named_import(
                &named
                    .imported
                    .clone()
                    .map_or(named.local.sym.clone(), |s| s.atom().as_ref().to_owned()),
                &named.local.sym,
                src,
            ),

            // import styles from "./Component.module.css"
            ImportSpecifier::Default(default) => self.new_import(&default.local.sym, src),

            // import * as styles from "./Component.module.css"
            ImportSpecifier::Namespace(namespace) => self.new_import(&namespace.local.sym, src),
            #[cfg(swc_ast_unknown)]
            _ => {}
        });

        // import styles from "./Component.module.css";
        // ↓ ↓ ↓ ↓ ↓ ↓
        // import "./Component.module.css";
        n.specifiers.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn class_name(cwd: &str, root: &str, filename: &str, src: &str) -> String {
        let mut config: Config = serde_json::from_str("{}").unwrap();
        config.root = root.into();
        let mut injector = Injector::new(cwd, filename, config);
        let styles = Atom::from("styles");
        injector.new_import(&styles, &src.into());
        injector.generated_name(&styles, &"foo".into())
    }

    #[test]
    fn equivalent_windows_paths_generate_the_same_class() {
        let expected = class_name("/app", "", "src/index.ts", "./main.css");
        for (cwd, root, filename, src) in [
            (r"C:\app", "", "/app/src/index.ts", "./main.css"),
            (r"C:\app", "", "src/index.ts", r"\app\src\main.css"),
            (r"C:\app", "", "c:/app/src/index.ts", "./main.css"),
            (r"c:\app", "", "src/index.ts", r"\\?\C:\app\src\main.css"),
            ("C:/app", "", "src/index.ts", "/c:/app/src/main.css"),
            (r"C:\work", "/app", "C:/app/src/index.ts", "./main.css"),
        ] {
            assert_eq!(
                class_name(cwd, root, filename, src),
                expected,
                "{cwd} {root} {filename} {src}"
            );
        }
    }

    #[test]
    fn rooted_import_inherits_the_importing_files_drive() {
        let name = |src| class_name("C:/app", "", "D:/app/src/index.ts", src);
        assert_eq!(name("/app/src/main.css"), name("D:/app/src/main.css"));
        assert_ne!(name("/app/src/main.css"), name("C:/app/src/main.css"));
        assert_eq!(name("D:/app/src/main.css"), "hjA0crSvjGo-");
    }

    #[test]
    fn parent_import_stops_at_the_drive_root() {
        let name = |src| class_name("C:/app", "", "src/index.ts", src);
        assert_eq!(name("../../../main.css"), name("C:/main.css"));

        let config = serde_json::from_str(r#"{"generate_scoped_name":"[folder][name]"}"#).unwrap();
        let injector = Injector::new("C:/app", "src/index.ts", config);
        let filepath = injector.filepath_from_src(&"../../../main.css".into());
        assert_eq!(injector.generator.generate("foo", filepath), "main");
    }

    #[test]
    fn resolves_windows_css_imports() {
        for filename in [r"src\hooks\index.ts", r"C:\app\src\hooks\index.ts"] {
            let config = serde_json::from_str("{}").unwrap();
            let injector = Injector::new(r"C:\app", filename, config);
            assert_eq!(
                injector.filepath_from_src(&"../styles/main.css".into()),
                PathBuf::from(if cfg!(windows) {
                    "C:/app/src/styles/main.css"
                } else {
                    "/C:/app/src/styles/main.css"
                })
            );
        }
    }

    #[test]
    fn equivalent_unc_paths_generate_the_same_class() {
        let name = |src| class_name(r"\\server\share\app", "", "src/index.ts", src);
        assert_eq!(
            name(r"\\?\UNC\server\share\app\src\main.css"),
            name("./main.css")
        );
        assert_eq!(name("/app/src/main.css"), name("./main.css"));
        assert_eq!(name(r"\\SERVER\share\app\src\main.css"), name("./main.css"));
        assert_eq!(name(r"\\server\SHARE\app\src\main.css"), name("./main.css"));
        assert_ne!(name(r"\\server\other\app\src\main.css"), name("./main.css"));
        assert_eq!(
            class_name(
                r"\\server\Проект\app",
                "",
                "src/index.ts",
                r"\\SERVER\проект\app\src\main.css"
            ),
            name("./main.css")
        );
    }

    #[test]
    #[cfg(not(windows))]
    fn preserves_literal_backslashes_in_unix_paths() {
        let config = serde_json::from_str("{}").unwrap();
        let injector = Injector::new("/app", "src/index.ts", config);
        assert_eq!(
            injector.filepath_from_src(&r"./assets\theme.css".into()),
            PathBuf::from(r"/app/src/assets\theme.css")
        );
    }
}
