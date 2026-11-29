// SPDX-License-Identifier: Apache-2.0
// Copyright (c) Viacheslav Shynkarenko

//! The languages the highlighter reads, and how a fence's label or a file's
//! name says which one a piece of code is in.

use super::spec::{self, Grammar};

/// A language the highlighter reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Language {
    /// Bash, sh, zsh and the other POSIX shells.
    Shell,
    /// C, and its headers.
    C,
    /// C++.
    Cpp,
    /// C#.
    CSharp,
    /// CMake: a `CMakeLists.txt` and the `.cmake` files it includes.
    CMake,
    /// CSS, and SCSS and Less, which write it the same way at a lexer's
    /// distance.
    Css,
    /// Dart.
    Dart,
    /// A unified diff.
    Diff,
    /// A Dockerfile.
    Dockerfile,
    /// Elixir.
    Elixir,
    /// Go.
    Go,
    /// GraphQL: a schema and the queries written against it.
    GraphQl,
    /// Groovy, and the Gradle builds and Jenkins pipelines written in it.
    Groovy,
    /// Haskell.
    Haskell,
    /// HashiCorp's configuration language: Terraform and its variables.
    Hcl,
    /// HTML, and XML, SVG and the component files of Vue and Svelte, which
    /// are written in the same tags.
    Html,
    /// A list of paths for a tool to leave alone, `#` opening a comment:
    /// `.gitignore`, `.dockerignore`.
    Ignore,
    /// Java.
    Java,
    /// JavaScript, and JSX.
    JavaScript,
    /// JSON, with the comments JSONC allows.
    Json,
    /// Kotlin.
    Kotlin,
    /// Lua.
    Lua,
    /// A makefile, and a `justfile`, which writes its recipes alike.
    Make,
    /// Markdown, and the code its fences hold in the language each names.
    Markdown,
    /// Miri.
    Miri,
    /// Objective-C.
    ObjectiveC,
    /// Perl.
    Perl,
    /// PHP.
    Php,
    /// PowerShell.
    PowerShell,
    /// Protocol Buffers.
    Protobuf,
    /// Python.
    Python,
    /// R.
    R,
    /// Ruby.
    Ruby,
    /// Rust.
    Rust,
    /// Scala.
    Scala,
    /// SQL, in any dialect's common words.
    Sql,
    /// Swift.
    Swift,
    /// TOML, and INI files, which write their sections and keys alike.
    Toml,
    /// TypeScript, and TSX.
    TypeScript,
    /// YAML.
    Yaml,
    /// Zig.
    Zig,
}

impl Language {
    /// Every language there is.
    pub const ALL: [Language; 41] = [
        Language::Shell,
        Language::C,
        Language::Cpp,
        Language::CSharp,
        Language::CMake,
        Language::Css,
        Language::Dart,
        Language::Diff,
        Language::Dockerfile,
        Language::Elixir,
        Language::Go,
        Language::GraphQl,
        Language::Groovy,
        Language::Haskell,
        Language::Hcl,
        Language::Html,
        Language::Ignore,
        Language::Java,
        Language::JavaScript,
        Language::Json,
        Language::Kotlin,
        Language::Lua,
        Language::Make,
        Language::Markdown,
        Language::Miri,
        Language::ObjectiveC,
        Language::Perl,
        Language::Php,
        Language::PowerShell,
        Language::Protobuf,
        Language::Python,
        Language::R,
        Language::Ruby,
        Language::Rust,
        Language::Scala,
        Language::Sql,
        Language::Swift,
        Language::Toml,
        Language::TypeScript,
        Language::Yaml,
        Language::Zig,
    ];

    /// What the language is called where the shell names it: an Editor
    /// buffer's header.
    pub const fn name(self) -> &'static str {
        match self {
            Language::Shell => "Shell",
            Language::C => "C",
            Language::Cpp => "C++",
            Language::CSharp => "C#",
            Language::CMake => "CMake",
            Language::Css => "CSS",
            Language::Dart => "Dart",
            Language::Diff => "Diff",
            Language::Dockerfile => "Dockerfile",
            Language::Elixir => "Elixir",
            Language::Go => "Go",
            Language::GraphQl => "GraphQL",
            Language::Groovy => "Groovy",
            Language::Haskell => "Haskell",
            Language::Hcl => "HCL",
            Language::Html => "HTML",
            Language::Ignore => "Ignore list",
            Language::Java => "Java",
            Language::JavaScript => "JavaScript",
            Language::Json => "JSON",
            Language::Kotlin => "Kotlin",
            Language::Lua => "Lua",
            Language::Make => "Makefile",
            Language::Markdown => "Markdown",
            Language::Miri => "Miri",
            Language::ObjectiveC => "Objective-C",
            Language::Perl => "Perl",
            Language::Php => "PHP",
            Language::PowerShell => "PowerShell",
            Language::Protobuf => "Protocol Buffers",
            Language::Python => "Python",
            Language::R => "R",
            Language::Ruby => "Ruby",
            Language::Rust => "Rust",
            Language::Scala => "Scala",
            Language::Sql => "SQL",
            Language::Swift => "Swift",
            Language::Toml => "TOML",
            Language::TypeScript => "TypeScript",
            Language::Yaml => "YAML",
            Language::Zig => "Zig",
        }
    }

    /// The language a code fence's label names — ```` ```rust ````,
    /// ```` ```py title="x" ````, Pandoc's ```` ```{.ts} ```` — by its first
    /// word, in any case, or `None`
    /// where the label names none the highlighter reads.
    pub fn from_label(label: &str) -> Option<Self> {
        let word = label
            .split(|c: char| c.is_whitespace() || matches!(c, ',' | '{' | '}' | ':'))
            .map(|word| word.trim_start_matches('.'))
            .find(|word| !word.is_empty())?;
        Self::named(&word.to_ascii_lowercase())
    }

    /// The language a file at `path` is written in, by its extension or, for
    /// the files named for what they are, by its name: `Dockerfile`,
    /// `Makefile`, `.gitignore`. `None` where neither says.
    pub fn from_path(path: &str) -> Option<Self> {
        let name = path.rsplit(is_path_separator).next().unwrap_or(path);
        let lower = name.to_ascii_lowercase();
        if let Some(language) = Self::by_file_name(&lower) {
            return Some(language);
        }
        let (stem, extension) = lower.rsplit_once('.')?;
        if stem.is_empty() {
            // A dot file, as `.bashrc`: its name is all it has to go by.
            return Self::named(extension.trim_end_matches("rc"));
        }
        Self::named(extension)
    }

    /// The language of a file called `name`, in lower case, where the whole
    /// name says it.
    fn by_file_name(name: &str) -> Option<Self> {
        Some(match name {
            "dockerfile" | "containerfile" => Language::Dockerfile,
            "makefile" | "gnumakefile" | "bsdmakefile" | "justfile" | ".justfile" => Language::Make,
            "cmakelists.txt" => Language::CMake,
            "jenkinsfile" => Language::Groovy,
            "cargo.lock" | "poetry.lock" | "uv.lock" | "pipfile" | ".editorconfig"
            | ".gitconfig" | ".gitmodules" | ".npmrc" | ".pylintrc" | ".flake8" => Language::Toml,
            "pipfile.lock" | "composer.lock" | "flake.lock" | ".babelrc" | ".swcrc" => {
                Language::Json
            }
            "yarn.lock" | ".clang-format" | ".clang-tidy" => Language::Yaml,
            "gemfile" | "rakefile" | "podfile" | "vagrantfile" | "brewfile" | "fastfile"
            | "appfile" | "guardfile" | "capfile" | "dangerfile" | "berksfile" => Language::Ruby,
            "tiltfile" | "sconstruct" | "sconscript" => Language::Python,
            ".zshrc" | ".bashrc" | ".profile" | ".bash_profile" | ".zprofile" | ".zshenv"
            | ".zlogin" | ".zlogout" | ".bash_aliases" | ".bash_logout" | ".env" | "pkgbuild"
            | "apkbuild" => Language::Shell,
            _ if name.starts_with("dockerfile.") => Language::Dockerfile,
            _ if name.starts_with(".env.") => Language::Shell,
            _ if name.starts_with('.') && name.ends_with("ignore") => Language::Ignore,
            _ => return None,
        })
    }

    /// The language `name` — a fence's word or an extension, in lower case —
    /// stands for.
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "sh" | "bash" | "zsh" | "ksh" | "shell" | "console" | "shellsession" | "fish"
            | "bats" | "command" | "env" | "dotenv" => Language::Shell,
            "c" | "h" => Language::C,
            "cpp" | "c++" | "cc" | "cxx" | "hpp" | "hh" | "hxx" | "ino" => Language::Cpp,
            "cs" | "csharp" | "c#" => Language::CSharp,
            "cmake" => Language::CMake,
            "css" | "scss" | "sass" | "less" => Language::Css,
            "dart" => Language::Dart,
            "diff" | "patch" => Language::Diff,
            "dockerfile" | "docker" | "containerfile" => Language::Dockerfile,
            "ex" | "exs" | "elixir" | "heex" => Language::Elixir,
            "go" | "golang" => Language::Go,
            "graphql" | "gql" | "graphqls" => Language::GraphQl,
            "groovy" | "gvy" | "gradle" | "jenkinsfile" => Language::Groovy,
            "hs" | "lhs" | "haskell" => Language::Haskell,
            "tf" | "tfvars" | "hcl" | "terraform" | "nomad" => Language::Hcl,
            "html" | "htm" | "xhtml" | "xml" | "svg" | "plist" | "xsl" | "xslt" | "xsd" | "vue"
            | "svelte" | "astro" | "xaml" | "csproj" | "fsproj" | "vbproj" | "props" | "resx"
            | "storyboard" | "xib" | "rss" | "atom" | "wsdl" | "hbs" | "handlebars"
            | "mustache" => Language::Html,
            "gitignore" | "ignore" => Language::Ignore,
            "java" => Language::Java,
            "js" | "javascript" | "jsx" | "mjs" | "cjs" | "node" | "es6" => Language::JavaScript,
            "json" | "jsonc" | "json5" | "jsonl" | "ndjson" | "geojson" | "ipynb" | "har"
            | "webmanifest" | "code-workspace" => Language::Json,
            "kt" | "kts" | "kotlin" => Language::Kotlin,
            "lua" => Language::Lua,
            "make" | "makefile" | "mk" | "mak" | "just" => Language::Make,
            "md" | "markdown" | "mdx" | "mkd" | "mdown" | "mdwn" | "rmd" | "qmd" => {
                Language::Markdown
            }
            "miri" | "mi" => Language::Miri,
            "objc" | "objective-c" | "objectivec" | "m" | "mm" => Language::ObjectiveC,
            "perl" | "pl" | "pm" => Language::Perl,
            "php" => Language::Php,
            "ps1" | "psm1" | "psd1" | "powershell" | "pwsh" | "ps" => Language::PowerShell,
            "proto" | "protobuf" => Language::Protobuf,
            "py" | "python" | "python3" | "py3" | "pyi" | "pyw" | "gyp" | "pyx" | "pxd" | "bzl"
            | "bazel" | "star" | "starlark" => Language::Python,
            "r" | "rscript" => Language::R,
            "rb" | "ruby" | "rake" | "gemspec" | "erb" | "ru" | "rbi" | "podspec" | "jbuilder"
            | "thor" => Language::Ruby,
            "rs" | "rust" => Language::Rust,
            "scala" | "sc" | "sbt" => Language::Scala,
            "sql" | "psql" | "mysql" | "sqlite" | "pgsql" | "plsql" => Language::Sql,
            "swift" => Language::Swift,
            "toml" | "ini" | "cfg" | "conf" | "properties" | "desktop" | "gitconfig"
            | "editorconfig" => Language::Toml,
            "ts" | "typescript" | "tsx" | "mts" | "cts" => Language::TypeScript,
            "yaml" | "yml" => Language::Yaml,
            "zig" | "zon" => Language::Zig,
            _ => return None,
        })
    }

    /// What starts a comment that runs to the end of a line, where the
    /// language has one: what the Editor makes a line a comment with.
    pub fn line_comment(self) -> Option<&'static str> {
        match self.spec() {
            Grammar::Code(spec) => spec.line_comments.first().copied(),
            Grammar::Markup | Grammar::Diff | Grammar::Markdown => None,
        }
    }

    /// How the language is read.
    pub(super) fn spec(self) -> Grammar {
        match self {
            Language::Shell => Grammar::Code(&spec::SHELL),
            Language::C => Grammar::Code(&spec::C),
            Language::Cpp => Grammar::Code(&spec::CPP),
            Language::CSharp => Grammar::Code(&spec::CSHARP),
            Language::CMake => Grammar::Code(&spec::CMAKE),
            Language::Css => Grammar::Code(&spec::CSS),
            Language::Dart => Grammar::Code(&spec::DART),
            Language::Diff => Grammar::Diff,
            Language::Dockerfile => Grammar::Code(&spec::DOCKERFILE),
            Language::Elixir => Grammar::Code(&spec::ELIXIR),
            Language::Go => Grammar::Code(&spec::GO),
            Language::GraphQl => Grammar::Code(&spec::GRAPHQL),
            Language::Groovy => Grammar::Code(&spec::GROOVY),
            Language::Haskell => Grammar::Code(&spec::HASKELL),
            Language::Hcl => Grammar::Code(&spec::HCL),
            Language::Html => Grammar::Markup,
            Language::Ignore => Grammar::Code(&spec::IGNORE),
            Language::Java => Grammar::Code(&spec::JAVA),
            Language::JavaScript => Grammar::Code(&spec::JAVASCRIPT),
            Language::Json => Grammar::Code(&spec::JSON),
            Language::Kotlin => Grammar::Code(&spec::KOTLIN),
            Language::Lua => Grammar::Code(&spec::LUA),
            Language::Make => Grammar::Code(&spec::MAKE),
            Language::Markdown => Grammar::Markdown,
            Language::Miri => Grammar::Code(&spec::MIRI),
            Language::ObjectiveC => Grammar::Code(&spec::OBJECTIVE_C),
            Language::Perl => Grammar::Code(&spec::PERL),
            Language::Php => Grammar::Code(&spec::PHP),
            Language::PowerShell => Grammar::Code(&spec::POWERSHELL),
            Language::Protobuf => Grammar::Code(&spec::PROTOBUF),
            Language::Python => Grammar::Code(&spec::PYTHON),
            Language::R => Grammar::Code(&spec::R),
            Language::Ruby => Grammar::Code(&spec::RUBY),
            Language::Rust => Grammar::Code(&spec::RUST),
            Language::Scala => Grammar::Code(&spec::SCALA),
            Language::Sql => Grammar::Code(&spec::SQL),
            Language::Swift => Grammar::Code(&spec::SWIFT),
            Language::Toml => Grammar::Code(&spec::TOML),
            Language::TypeScript => Grammar::Code(&spec::TYPESCRIPT),
            Language::Yaml => Grammar::Code(&spec::YAML),
            Language::Zig => Grammar::Code(&spec::ZIG),
        }
    }
}

// Searched with a named function rather than a char array: a `[char; N]`
// pattern shares its searcher with every other one of that length in the
// crate, and under the release profile's `opt-level = "z"` one more caller
// stopped it being inlined into `text::one_line`, which a megabyte prompt
// runs through on every frame.
/// Whether `c` separates a path's directories, on any system.
fn is_path_separator(c: char) -> bool {
    matches!(c, '/' | '\\')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_fence_label_names_its_language_by_its_first_word_in_any_case() {
        assert_eq!(Language::from_label("rust"), Some(Language::Rust));
        assert_eq!(
            Language::from_label("Python title=\"x\""),
            Some(Language::Python)
        );
        assert_eq!(Language::from_label("rust,ignore"), Some(Language::Rust));
        assert_eq!(Language::from_label("{.ts}"), Some(Language::TypeScript));
        assert_eq!(Language::from_label("miri"), Some(Language::Miri));
        assert_eq!(Language::from_label("text"), None);
        assert_eq!(Language::from_label(""), None);
    }

    #[test]
    fn a_path_names_its_language_by_extension_or_by_the_whole_name() {
        assert_eq!(
            Language::from_path("crates/tui/src/ui.rs"),
            Some(Language::Rust)
        );
        assert_eq!(
            Language::from_path("/repo/App.TSX"),
            Some(Language::TypeScript)
        );
        assert_eq!(
            Language::from_path("bench/x/spectral-norm.mi"),
            Some(Language::Miri)
        );
        assert_eq!(
            Language::from_path("docker/Dockerfile"),
            Some(Language::Dockerfile)
        );
        assert_eq!(Language::from_path("Makefile"), Some(Language::Make));
        assert_eq!(
            Language::from_path("/home/me/.zshrc"),
            Some(Language::Shell)
        );
        assert_eq!(Language::from_path("C:\\src\\main.go"), Some(Language::Go));
        assert_eq!(Language::from_path("README"), None);
        assert_eq!(Language::from_path("notes.txt"), None);
        assert_eq!(Language::from_path(""), None);
    }

    #[test]
    fn markdown_and_the_common_build_config_and_schema_files_name_their_language() {
        let named = [
            ("README.md", Language::Markdown),
            ("docs/guide.MDX", Language::Markdown),
            ("CHANGES.markdown", Language::Markdown),
            ("web/App.vue", Language::Html),
            ("src/routes/+page.svelte", Language::Html),
            ("infra/main.tf", Language::Hcl),
            ("prod.tfvars", Language::Hcl),
            ("CMakeLists.txt", Language::CMake),
            ("cmake/deps.cmake", Language::CMake),
            ("app/build.gradle", Language::Groovy),
            ("Jenkinsfile", Language::Groovy),
            ("api/schema.graphql", Language::GraphQl),
            ("proto/user.proto", Language::Protobuf),
            (".gitignore", Language::Ignore),
            ("web/.dockerignore", Language::Ignore),
            (".env", Language::Shell),
            (".env.local", Language::Shell),
            (".envrc", Language::Shell),
            ("justfile", Language::Make),
            ("ios/Podfile", Language::Ruby),
            ("tools/BUILD.bazel", Language::Python),
            ("yarn.lock", Language::Yaml),
            ("poetry.lock", Language::Toml),
            (".gitconfig", Language::Toml),
            ("notebook.ipynb", Language::Json),
        ];
        for (path, language) in named {
            assert_eq!(Language::from_path(path), Some(language), "{path}");
        }
        assert_eq!(
            Language::from_path("scripts/build"),
            None,
            "a script with no extension says nothing of its language"
        );
        for (label, language) in [
            ("markdown", Language::Markdown),
            ("md", Language::Markdown),
            ("hcl", Language::Hcl),
            ("terraform", Language::Hcl),
            ("graphql", Language::GraphQl),
            ("proto", Language::Protobuf),
            ("groovy", Language::Groovy),
            ("cmake", Language::CMake),
            ("gitignore", Language::Ignore),
            ("vue", Language::Html),
        ] {
            assert_eq!(Language::from_label(label), Some(language), "{label}");
        }
    }

    #[test]
    fn every_language_is_listed_once() {
        for (at, language) in Language::ALL.iter().enumerate() {
            assert!(
                !Language::ALL[..at].contains(language),
                "{language:?} twice"
            );
        }
    }
}
