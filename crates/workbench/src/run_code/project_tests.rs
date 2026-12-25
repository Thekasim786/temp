use std::sync::atomic::{AtomicU32, Ordering};

use super::*;

/// A folder of project files, removed at the end.
struct Dir(PathBuf);

impl Dir {
    fn new(files: &[(&str, &str)]) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "knurl-run-project-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let dir = Dir(dir);
        for (path, text) in files {
            dir.write(path, text);
        }
        dir
    }

    fn write(&self, path: &str, text: &str) {
        let path = self.0.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn run(&self, file: &str, language: &str) -> Found {
        self.run_with(file, language, &|_| None)
    }

    /// Plans `file` with every program "installed" in tools/bin, except the batch
    /// files Windows has instead of some.
    fn run_with(
        &self,
        file: &str,
        language: &str,
        env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
    ) -> Found {
        let bin = self.0.join("tools").join("bin");
        let find = |name: &str| {
            let batch = matches!(name, "flutter" | "npm" | "mvn" | "gradle" | "kotlinc");
            let name = match (cfg!(windows), batch) {
                (true, true) => format!("{name}.cmd"),
                (true, false) => format!("{name}.exe"),
                _ => name.to_string(),
            };
            Some(bin.join(name))
        };
        let file = file.split('/').fold(self.0.clone(), |p, part| p.join(part));
        plan(
            language,
            &Target {
                file: &file,
                source: &file,
                workspace: Some(&self.0),
                output: &self.0.join("out").join("prog"),
            },
            &Tools {
                find: &find,
                env,
                home: None,
            },
        )
    }
}

impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A step as "program arg arg", the program by its name alone.
fn shown(plan: &Plan) -> Vec<String> {
    plan.steps
        .iter()
        .map(|(program, args)| {
            let mut words = vec![program.file_stem().unwrap().to_string_lossy().into_owned()];
            words.extend(args.iter().cloned());
            words.join(" ")
        })
        .collect()
}

fn ok(found: Found) -> Plan {
    found.expect("a project").expect("a plan")
}

const FLUTTER: &str = "name: app\ndependencies:\n  flutter:\n    sdk: flutter\n";

#[test]
fn flutter_apps_run_test_and_retarget() {
    let dir = Dir::new(&[
        ("app/pubspec.yaml", FLUTTER),
        ("app/lib/main.dart", "void main() => runApp(App());\n"),
        ("app/lib/page.dart", "class Page {\n  void main() {}\n}\n"),
        ("app/lib/main_dev.dart", "Future<void> main() async {}\n"),
        ("app/test/page_test.dart", "void main() {}\n"),
        ("app/tool/gen.dart", "void main() {}\n"),
        (
            "app/android/app/build.gradle",
            "id 'com.android.application'",
        ),
        ("app/android/app/src/main/kotlin/Main.kt", ""),
        // Where Flutter lives, set up.
        ("tools/packages/flutter_tools/pubspec.yaml", ""),
        ("tools/bin/cache/flutter_tools.snapshot", ""),
        ("tools/bin/cache/dart-sdk/bin/dart.exe", ""),
    ]);
    // On Windows Flutter is started through its own Dart, never flutter.bat.
    let args = |found: Found| {
        let plan = ok(found);
        assert_eq!(plan.cwd, dir.0.join("app"));
        let (program, args) = &plan.steps[0];
        if cfg!(windows) {
            assert!(program.ends_with("bin/cache/dart-sdk/bin/dart.exe"));
            assert!(args[0].starts_with("--packages="));
            assert!(args[1].ends_with("flutter_tools.snapshot"));
            args[2..].join(" ")
        } else {
            args.join(" ")
        }
    };
    assert_eq!(args(dir.run("app/lib/main.dart", "dart")), "run");
    assert_eq!(args(dir.run("app/lib/page.dart", "dart")), "run");
    assert_eq!(
        args(dir.run("app/lib/main_dev.dart", "dart")),
        "run -t lib/main_dev.dart"
    );
    assert_eq!(
        args(dir.run("app/test/page_test.dart", "dart")),
        "test test/page_test.dart"
    );
    // Android code of a Flutter app runs the Flutter app.
    assert_eq!(
        args(dir.run("app/android/app/src/main/kotlin/Main.kt", "kotlin")),
        "run"
    );
    let tool = ok(dir.run("app/tool/gen.dart", "dart"));
    assert_eq!(shown(&tool), ["dart run tool/gen.dart"]);
}

#[cfg(windows)]
#[test]
fn an_unfinished_flutter_is_explained() {
    let dir = Dir::new(&[
        ("pubspec.yaml", FLUTTER),
        ("lib/main.dart", "void main() {}\n"),
        ("tools/packages/flutter_tools/pubspec.yaml", ""),
    ]);
    let err = dir.run("lib/main.dart", "dart").unwrap().unwrap_err();
    assert!(err.contains("flutter doctor"), "{err}");
}

const ANDROID: &str = r#"plugins { alias(libs.plugins.android.application) }
android {
    namespace = "com.example.base"
    defaultConfig { applicationId = "com.example.shop" } // not "com.example.old"
    buildTypes { getByName("debug") { applicationIdSuffix = ".debug" } }
}"#;

#[test]
fn android_apps_are_built_installed_and_opened() {
    let dir = Dir::new(&[
        ("settings.gradle.kts", ""),
        ("gradle/wrapper/gradle-wrapper.jar", ""),
        ("app/build.gradle.kts", ANDROID),
        ("app/src/main/java/com/a/Main.kt", ""),
        ("app/src/test/java/com/a/MainTest.kt", ""),
        ("core/build.gradle.kts", "id(\"com.android.library\")"),
        ("core/src/main/java/com/a/Core.kt", ""),
    ]);
    // An app's own file, and a library's: the app runs either way.
    for file in [
        "app/src/main/java/com/a/Main.kt",
        "core/src/main/java/com/a/Core.kt",
    ] {
        let plan = ok(dir.run(file, "kotlin"));
        assert_eq!(plan.cwd, dir.0);
        let steps = shown(&plan);
        assert!(steps[0].starts_with("java "), "{}", steps[0]);
        assert!(
            steps[0].ends_with("GradleWrapperMain :app:installDebug --console=plain"),
            "{}",
            steps[0]
        );
        assert_eq!(
            steps[1],
            "adb shell monkey -p com.example.shop.debug -c android.intent.category.LAUNCHER 1"
        );
    }
    let test = ok(dir.run("app/src/test/java/com/a/MainTest.kt", "kotlin"));
    assert_eq!(test.steps.len(), 1);
    assert!(shown(&test)[0].contains(":app:testDebugUnitTest"));

    // The SDK in ANDROID_HOME is used before anything on PATH.
    let adb = format!("sdk/platform-tools/adb{}", std::env::consts::EXE_SUFFIX);
    dir.write(&adb, "");
    let sdk = dir.0.join("sdk").into_os_string();
    let env = |name: &str| (name == "ANDROID_HOME").then(|| sdk.clone());
    let plan = ok(dir.run_with("app/src/main/java/com/a/Main.kt", "kotlin", &env));
    assert!(plan.steps[1].0.starts_with(dir.0.join("sdk")));
}

#[test]
fn an_app_id_is_checked_before_it_reaches_the_device() {
    let id = |s: &str| android_app_id(s);
    assert_eq!(id("applicationId 'com.a.b'").as_deref(), Some("com.a.b"));
    assert_eq!(
        id("namespace = \"com.a_1.b\"").as_deref(),
        Some("com.a_1.b")
    );
    // A release build's suffix is not the debug build's.
    assert_eq!(
        id("applicationId \"a.b\"\nrelease { applicationIdSuffix \".r\" }").as_deref(),
        Some("a.b")
    );
    for bad in [
        "applicationId \"com.a; reboot\"",
        "applicationId \"com.a$(id)\"",
        "applicationId \"nodots\"",
        "applicationId \"a..b\"",
        "applicationId appId",
        "applicationId \"unclosed",
        "",
    ] {
        assert_eq!(id(bad), None, "{bad}");
    }
}

#[test]
fn jvm_projects_use_their_build_tool() {
    let dir = Dir::new(&[
        ("g/settings.gradle", ""),
        ("g/gradle/wrapper/gradle-wrapper.jar", ""),
        ("g/build.gradle", "plugins {\n  id 'application'\n}\n"),
        ("g/src/main/java/A.java", ""),
        ("s/settings.gradle", ""),
        ("s/gradle/wrapper/gradle-wrapper.jar", ""),
        (
            "s/build.gradle",
            "id 'org.springframework.boot' version '3.4.0'",
        ),
        ("s/src/main/java/A.java", ""),
        ("s/src/test/java/ATest.java", ""),
        ("lib/build.gradle", "plugins { id 'java-library' }"),
        ("lib/src/main/java/A.java", ""),
        (
            "m/pom.xml",
            "<artifactId>spring-boot-maven-plugin</artifactId>",
        ),
        ("m/.mvn/wrapper/maven-wrapper.jar", ""),
        ("m/src/main/java/A.java", ""),
    ]);
    let last = |file: &str| {
        let plan = ok(dir.run(file, "java"));
        shown(&plan)[0].clone()
    };
    assert!(last("g/src/main/java/A.java").contains(" :run "));
    assert!(last("s/src/main/java/A.java").contains(" :bootRun "));
    assert!(last("s/src/test/java/ATest.java").contains(" :test "));
    assert!(last("m/src/main/java/A.java").ends_with("--batch-mode spring-boot:run"));
    // A library has nothing to run: the file runs on its own.
    assert_eq!(dir.run("lib/src/main/java/A.java", "java"), None);
}

#[test]
fn packages_of_other_languages_run_whole() {
    let dir = Dir::new(&[
        ("net/App.csproj", "<Project/>"),
        ("net/src/Program.cs", ""),
        ("nett/T.csproj", "Microsoft.NET.Test.Sdk"),
        ("nett/T.cs", ""),
        ("two/A.csproj", ""),
        ("two/B.csproj", ""),
        ("two/P.cs", ""),
        ("go/go.mod", "module x"),
        ("go/cmd/main.go", "// c\npackage main // x\n"),
        ("go/lib/a.go", "package lib\n"),
        ("go/lib/a_test.go", "package lib\n"),
        ("rs/Cargo.toml", ""),
        ("rs/src/main.rs", ""),
        ("rs/examples/e.rs", ""),
        ("rs/tests/t.rs", ""),
        ("sw/Package.swift", ""),
        ("sw/Sources/a/main.swift", ""),
        ("zig/build.zig", "b.step(\"run\", \"Run\")"),
        ("zig/src/main.zig", ""),
        ("dt/pubspec.yaml", "name: x\n"),
        ("dt/bin/x.dart", ""),
    ]);
    let run = |file: &str, language| shown(&ok(dir.run(file, language)))[0].clone();
    let net = text(&dir.0.join("net").join("App.csproj"));
    assert_eq!(
        run("net/src/Program.cs", "csharp"),
        format!("dotnet run --project {net}")
    );
    assert!(run("nett/T.cs", "csharp").starts_with("dotnet test "));
    assert_eq!(dir.run("two/P.cs", "csharp"), None);
    assert_eq!(run("go/cmd/main.go", "go"), "go run .");
    assert_eq!(run("go/lib/a_test.go", "go"), "go test -v .");
    assert_eq!(dir.run("go/lib/a.go", "go"), None);
    assert!(run("rs/src/main.rs", "rust").starts_with("cargo run --manifest-path "));
    assert!(run("rs/examples/e.rs", "rust").starts_with("cargo run --example e "));
    assert!(run("rs/tests/t.rs", "rust").starts_with("cargo test --test t "));
    assert_eq!(run("sw/Sources/a/main.swift", "swift"), "swift run");
    assert_eq!(run("zig/src/main.zig", "zig"), "zig build run");
    assert_eq!(run("dt/bin/x.dart", "dart"), "dart run bin/x.dart");
}

#[test]
fn cmake_projects_build_the_program_that_lists_the_file() {
    let dir = Dir::new(&[
        (
            "CMakeLists.txt",
            "project(Demo CXX)\n# add_executable(old old.cpp)\nadd_executable(${PROJECT_NAME} src/main.cpp)\n\
             add_executable(tool\n  src/tool.cpp)\n",
        ),
        ("src/main.cpp", ""),
        ("src/tool.cpp", ""),
    ]);
    for (file, name) in [("src/main.cpp", "Demo"), ("src/tool.cpp", "tool")] {
        let plan = ok(dir.run(file, "cpp"));
        assert_eq!(plan.steps.len(), 3);
        assert!(shown(&plan)[1].ends_with(&format!("--target {name}")));
        assert_eq!(plan.steps[2].0.file_stem().unwrap(), name);
        // Nothing is built inside the project.
        assert!(plan.steps[2].0.starts_with(dir.0.join("out")));
    }
    for bad in [
        "add_executable(-x a.c)",
        "add_executable(../x a.c)",
        "add_executable(${N} a.c)",
    ] {
        assert_eq!(cmake_target(bad, Some("p"), "a.c"), None, "{bad}");
    }
}

#[test]
fn web_apps_run_their_script() {
    let dir = Dir::new(&[
        ("next/package.json", r#"{"scripts": {"dev": "next dev"}}"#),
        ("next/node_modules/x/index.js", ""),
        ("next/app/page.tsx", ""),
        ("next/tool.ts", ""),
        (
            "rn/package.json",
            r#"{"dependencies": {"react-native": "1"}, "scripts": {"android": "x", "start": "y"}}"#,
        ),
        ("rn/App.js", ""),
        ("none/package.json", "{}"),
        ("none/a.vue", ""),
        ("loose/a.jsx", ""),
        ("tools/bin/node_modules/npm/bin/npm-cli.js", ""),
        ("node_modules/tsx/dist/cli.mjs", ""),
    ]);
    let script = |file: &str, language| {
        let plan = ok(dir.run(file, language));
        let (_, args) = &plan.steps[0];
        args[args.len() - 2..].join(" ")
    };
    assert_eq!(script("next/app/page.tsx", "typescriptreact"), "run dev");
    // A React Native app starts from any of its files.
    std::fs::create_dir_all(dir.0.join("rn/node_modules")).unwrap();
    assert_eq!(script("rn/App.js", "javascript"), "run android");
    // A plain script runs alone, here with the workspace's tsx.
    let plan = ok(dir.run("next/tool.ts", "typescript"));
    assert!(plan.steps[0].1[0].ends_with("cli.mjs"));
    for (file, language) in [("none/a.vue", "vue"), ("loose/a.jsx", "javascriptreact")] {
        let err = dir.run(file, language).unwrap().unwrap_err();
        assert!(err.contains("package.json"), "{err}");
    }
}

#[test]
fn nothing_above_the_open_folder_is_used() {
    let dir = Dir::new(&[
        ("Cargo.toml", ""),
        ("open/src/main.rs", ""),
        ("other/x.rs", ""),
        ("other/sub/y.rs", ""),
        ("other/Cargo.toml", ""),
    ]);
    let open = dir.0.join("open");
    let find = |name: &str| Some(PathBuf::from(name));
    let tools = Tools {
        find: &find,
        env: &|_| None,
        home: None,
    };
    let run = |file: &str| {
        let file = dir.0.join(file);
        let output = dir.0.join("out");
        plan(
            "rust",
            &Target {
                file: &file,
                source: &file,
                workspace: Some(&open),
                output: &output,
            },
            &tools,
        )
    };
    assert_eq!(
        run("open/src/main.rs"),
        None,
        "the open folder is the limit"
    );
    assert_eq!(
        run("other/sub/y.rs"),
        None,
        "elsewhere only the file's folder"
    );
    assert!(run("other/x.rs").is_some());
}
