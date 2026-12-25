//! Finding the tools projects are run with, as real programs.
//!
//! On Windows many tools are batch files (`flutter.bat`, `gradlew.bat`, `npm.cmd`,
//! `mvn.cmd`, `kotlinc.bat`). Those go through cmd.exe, which reads a file name as part
//! of a command line, so Run Code never starts one. Each of them only starts another
//! program (Dart, Java, Node) with fixed arguments; we start that program ourselves.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use super::is_batch_file;

/// A program (a full path) and the arguments that make it the tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Tool {
    program: PathBuf,
    args: Vec<String>,
}

impl Tool {
    fn plain(program: PathBuf) -> Self {
        Self {
            program,
            args: Vec::new(),
        }
    }

    fn new(program: PathBuf, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        Self {
            program,
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// The step that runs the tool with `args`.
    pub(super) fn step(
        &self,
        args: impl IntoIterator<Item = impl Into<String>>,
    ) -> (PathBuf, Vec<String>) {
        let mut all = self.args.clone();
        all.extend(args.into_iter().map(Into::into));
        (self.program.clone(), all)
    }
}

/// How tools are looked up; tests bring their own.
pub(crate) struct Tools<'a> {
    /// Looks a program up on PATH.
    pub find: &'a dyn Fn(&str) -> Option<PathBuf>,
    /// Reads an environment variable.
    pub env: &'a dyn Fn(&str) -> Option<OsString>,
    pub home: Option<PathBuf>,
}

fn text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn exe(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}{}", std::env::consts::EXE_SUFFIX))
}

impl Tools<'_> {
    /// `name` on PATH, unless it is a batch file.
    fn real(&self, name: &str) -> Option<PathBuf> {
        (self.find)(name).filter(|p| !is_batch_file(p))
    }

    /// `name` for a step that names its program: Flutter's `dart` is a batch file on
    /// Windows, so the Dart it starts is used.
    pub(super) fn program(&self, name: &str) -> Option<PathBuf> {
        if name == "dart" {
            return self.dart().or_else(|| (self.find)(name));
        }
        (self.find)(name)
    }

    fn env_dir(&self, name: &str) -> Option<PathBuf> {
        (self.env)(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    }

    /// The Flutter folder, from where `flutter` or its `dart` is on PATH.
    fn flutter_root(&self) -> Option<PathBuf> {
        ["flutter", "dart"].iter().find_map(|name| {
            let program = (self.find)(name)?;
            let program = program.canonicalize().map_or(program, plain_path);
            let root = program.parent()?.parent()?;
            root.join("packages")
                .join("flutter_tools")
                .is_dir()
                .then(|| root.to_path_buf())
        })
    }

    pub(super) fn dart(&self) -> Option<PathBuf> {
        self.real("dart").or_else(|| {
            let sdk = self.flutter_root()?.join("bin/cache/dart-sdk/bin");
            Some(exe(&sdk, "dart")).filter(|p| p.is_file())
        })
    }

    pub(super) fn flutter(&self) -> Result<Tool, String> {
        if let Some(program) = self.real("flutter") {
            return Ok(Tool::plain(program));
        }
        let root = self.flutter_root().ok_or(
            "Flutter was not found, so this project cannot be run. Install it and put its \
             bin folder on PATH.",
        )?;
        let cache = root.join("bin").join("cache");
        let dart = exe(&cache.join("dart-sdk").join("bin"), "dart");
        let snapshot = cache.join("flutter_tools.snapshot");
        if !dart.is_file() || !snapshot.is_file() {
            return Err(
                "Flutter has not finished setting itself up: run \"flutter doctor\" once in a \
                 terminal, then try again."
                    .into(),
            );
        }
        let packages = root.join("packages/flutter_tools/.dart_tool/package_config.json");
        Ok(Tool::new(
            dart,
            [format!("--packages={}", text(&packages)), text(&snapshot)],
        ))
    }

    /// Java. Android builds need a recent one, so for them the Java that comes with
    /// Android Studio is preferred to whatever is on PATH.
    pub(super) fn java(&self, android: bool) -> Result<PathBuf, String> {
        let from_home = self
            .env_dir("JAVA_HOME")
            .map(|home| exe(&home.join("bin"), "java"))
            .filter(|p| p.is_file());
        let studio = || {
            let mut homes = Vec::new();
            if cfg!(windows) {
                if let Some(files) = self.env_dir("ProgramFiles") {
                    homes.push(files.join("Android").join("Android Studio").join("jbr"));
                }
            } else if cfg!(target_os = "macos") {
                homes.push("/Applications/Android Studio.app/Contents/jbr/Contents/Home".into());
            } else {
                homes.push(PathBuf::from("/opt/android-studio/jbr"));
                homes.extend(self.home.as_ref().map(|h| h.join("android-studio/jbr")));
            }
            homes
                .into_iter()
                .map(|home| exe(&home.join("bin"), "java"))
                .find(|p| p.is_file())
        };
        from_home
            .or_else(|| {
                if android {
                    studio().or_else(|| self.real("java"))
                } else {
                    self.real("java").or_else(studio)
                }
            })
            .ok_or_else(|| {
                "Java was not found. Install a JDK and put it on PATH, or set JAVA_HOME.".into()
            })
    }

    /// Gradle for the build in `root`: the project's own wrapper, else one on PATH.
    pub(super) fn gradle(&self, root: &Path, android: bool) -> Result<Tool, String> {
        let jar = root.join("gradle/wrapper/gradle-wrapper.jar");
        if jar.is_file() {
            return Ok(Tool::new(
                self.java(android)?,
                [
                    "-Dorg.gradle.appname=gradlew".to_string(),
                    "-classpath".into(),
                    text(&jar),
                    "org.gradle.wrapper.GradleWrapperMain".into(),
                ],
            ));
        }
        self.real("gradle").map(Tool::plain).ok_or_else(|| {
            "This Gradle project has no wrapper (gradle/wrapper/gradle-wrapper.jar). Add one \
             with \"gradle wrapper\", then try again."
                .into()
        })
    }

    /// Maven for the project in `root`: its own wrapper, else the one on PATH.
    pub(super) fn maven(&self, root: &Path) -> Result<Tool, String> {
        let project = format!("-Dmaven.multiModuleProjectDirectory={}", text(root));
        let jar = root.join(".mvn/wrapper/maven-wrapper.jar");
        if jar.is_file() {
            return Ok(Tool::new(
                self.java(false)?,
                [
                    project,
                    "-classpath".into(),
                    text(&jar),
                    "org.apache.maven.wrapper.MavenWrapperMain".into(),
                ],
            ));
        }
        let found = (self.find)("mvn").ok_or(
            "Maven was not found, so this project cannot be run. Install it and put it on PATH.",
        )?;
        if !is_batch_file(&found) {
            return Ok(Tool::plain(found));
        }
        // <maven>/bin/mvn.cmd starts Java with the launcher in <maven>/boot.
        let home = found.parent().and_then(Path::parent);
        let launcher = home.and_then(|home| {
            super::project::files_in(&home.join("boot"))
                .into_iter()
                .find(|p| {
                    p.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy();
                        n.starts_with("plexus-classworlds") && n.ends_with(".jar")
                    })
                })
        });
        let (Some(home), Some(launcher)) = (home, launcher) else {
            return Err(format!("{} is not a Maven installation.", found.display()));
        };
        Ok(Tool::new(
            self.java(false)?,
            [
                "-classpath".to_string(),
                text(&launcher),
                format!(
                    "-Dclassworlds.conf={}",
                    text(&home.join("bin").join("m2.conf"))
                ),
                format!("-Dmaven.home={}", text(home)),
                project,
                "org.codehaus.plexus.classworlds.launcher.Launcher".into(),
            ],
        ))
    }

    pub(super) fn kotlinc(&self) -> Result<Tool, String> {
        let found = (self.find)("kotlinc").ok_or(
            "kotlinc was not found, so this file cannot be run. Install the Kotlin compiler \
             and put it on PATH.",
        )?;
        if !is_batch_file(&found) {
            return Ok(Tool::plain(found));
        }
        let lib = found
            .parent()
            .and_then(Path::parent)
            .map(|home| home.join("lib"))
            .filter(|lib| lib.join("kotlin-preloader.jar").is_file())
            .ok_or_else(|| format!("{} is not a Kotlin installation.", found.display()))?;
        Ok(Tool::new(
            self.java(false)?,
            [
                "-cp".to_string(),
                text(&lib.join("kotlin-preloader.jar")),
                "org.jetbrains.kotlin.preloading.Preloader".into(),
                "-cp".into(),
                text(&lib.join("kotlin-compiler.jar")),
                "org.jetbrains.kotlin.cli.jvm.K2JVMCompiler".into(),
            ],
        ))
    }

    pub(super) fn node(&self) -> Option<PathBuf> {
        self.real("node")
    }

    pub(super) fn npm(&self) -> Result<Tool, String> {
        if let Some(npm) = self.real("npm") {
            return Ok(Tool::plain(npm));
        }
        let missing = "npm was not found, so this project cannot be run. Install Node.js.";
        let node = self.node().ok_or(missing)?;
        // npm.cmd and npm's script sit next to each other: beside Node, or in the
        // user's npm folder after npm updated itself.
        let script = [(self.find)("npm"), Some(node.clone())]
            .into_iter()
            .flatten()
            .filter_map(|p| Some(p.parent()?.join("node_modules/npm/bin/npm-cli.js")))
            .find(|p| p.is_file())
            .ok_or(missing)?;
        Ok(Tool::new(node, [text(&script)]))
    }

    /// Android's device tool, from the SDK.
    pub(super) fn adb(&self) -> Result<PathBuf, String> {
        let default = if cfg!(windows) {
            self.env_dir("LOCALAPPDATA").map(|d| d.join("Android\\Sdk"))
        } else if cfg!(target_os = "macos") {
            self.home.as_ref().map(|h| h.join("Library/Android/sdk"))
        } else {
            self.home.as_ref().map(|h| h.join("Android/Sdk"))
        };
        [
            self.env_dir("ANDROID_HOME"),
            self.env_dir("ANDROID_SDK_ROOT"),
            default,
        ]
        .into_iter()
        .flatten()
        .map(|sdk| exe(&sdk.join("platform-tools"), "adb"))
        .find(|p| p.is_file())
        .or_else(|| self.real("adb"))
        .ok_or_else(|| {
            "The Android SDK was not found, so the app cannot be installed. Install Android \
             Studio, or set ANDROID_HOME to the SDK's folder."
                .into()
        })
    }
}

/// A canonical path without Windows' `\\?\` prefix, which some tools cannot read.
fn plain_path(path: PathBuf) -> PathBuf {
    match path.to_str().and_then(|p| p.strip_prefix(r"\\?\")) {
        Some(rest) if !rest.starts_with("UNC\\") => PathBuf::from(rest),
        _ => path,
    }
}
