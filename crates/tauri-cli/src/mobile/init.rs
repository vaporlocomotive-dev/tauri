// Copyright 2019-2024 Tauri Programme within The Commons Conservancy
// SPDX-License-Identifier: Apache-2.0
// SPDX-License-Identifier: MIT

use super::{Target, get_app};
use crate::{
  ConfigValue, Result,
  error::Context as _,
  helpers::app_paths::Dirs,
  helpers::{config::get_config as get_tauri_config, template::JsonMap},
  interface::AppInterface,
};
use cargo_mobile2::{
  config::app::App,
  reserved_names::KOTLIN_ONLY_KEYWORDS,
  util::{
    self,
    cli::{Report, TextWrapper},
  },
};
use handlebars::{
  Context, Handlebars, Helper, HelperResult, Output, RenderContext, RenderError, RenderErrorReason,
};

use std::{
  env::var_os,
  path::{Path, PathBuf},
};

pub fn command(
  target: Target,
  ci: bool,
  reinstall_deps: bool,
  skip_targets_install: bool,
  config: Vec<ConfigValue>,
) -> Result<()> {
  let dirs = crate::helpers::app_paths::resolve_dirs()?;
  let wrapper = TextWrapper::default();

  exec(
    target,
    &wrapper,
    ci,
    reinstall_deps,
    skip_targets_install,
    config,
    dirs,
  )?;
  Ok(())
}

fn exec(
  target: Target,
  wrapper: &TextWrapper,
  #[allow(unused_variables)] non_interactive: bool,
  #[allow(unused_variables)] reinstall_deps: bool,
  skip_targets_install: bool,
  config: Vec<ConfigValue>,
  dirs: Dirs,
) -> Result<App> {
  let tauri_config = get_tauri_config(
    target.platform_target(),
    &config.iter().map(|conf| &conf.0).collect::<Vec<_>>(),
    dirs.tauri,
  )?;

  let app = get_app(
    target,
    &tauri_config,
    &AppInterface::new(&tauri_config, None, dirs.tauri)?,
    dirs.tauri,
  );

  let (handlebars, mut map) = handlebars(&app);

  let mut args = std::env::args_os();

  let (binary, mut build_args) = args
    .next()
    .map(|bin| {
      let bin_path = PathBuf::from(&bin);
      let mut build_args = vec!["tauri".to_string()];

      if let Some(bin_stem) = bin_path.file_stem() {
        let r = regex::Regex::new("(nodejs|node)\\-?([1-9]*)*$").unwrap();
        if r.is_match(&bin_stem.to_string_lossy()) {
          if var_os("PNPM_PACKAGE_NAME").is_some() {
            return Ok(("pnpm".into(), build_args));
          } else if is_pnpm_dlx() {
            return Ok(("pnpm".into(), vec!["dlx".into(), "@tauri-apps/cli".into()]));
          } else if is_pnpm_run() {
            return Ok(("pnpm".into(), build_args));
          } else if let Some(manager_stem) = var_os("npm_execpath")
            .and_then(|path| PathBuf::from(path).file_stem().map(|stem| stem.to_owned()))
          {
            let is_npm = manager_stem == "npm-cli";
            let binary = if is_npm {
              "npm".into()
            } else if manager_stem == "npx-cli" {
              "npx".into()
            } else {
              manager_stem
            };

            if is_npm {
              build_args.insert(0, "run".into());
              build_args.insert(1, "--".into());
            }

            return Ok((binary, build_args));
          }

          let cwd = std::env::current_dir().context("failed to resolve current directory")?;
          let task_dir = match target {
            Target::Android => dirs.tauri.to_path_buf(),
            #[cfg(target_os = "macos")]
            Target::Ios => dirs.tauri.join("gen/apple"),
          };
          return node_script_command(bin_path, args.next(), &cwd, &task_dir)
            .context("could not find the Node CLI entry script; run the Tauri CLI directly or through a package manager");
        } else if bin_stem == "deno" {
          build_args.insert(0, "task".into());
          return Ok((std::ffi::OsString::from("deno"), build_args));
        } else if !cfg!(debug_assertions) && bin_stem == "cargo-tauri" {
          return Ok((std::ffi::OsString::from("cargo"), build_args));
        }
      }

      Ok((bin, build_args))
    })
    .transpose()?
    .unwrap_or_else(|| (std::ffi::OsString::from("cargo"), vec!["tauri".into()]));

  build_args.push(target.command_name().into());
  build_args.push(target.ide_build_script_name().into());

  let mut binary = binary.to_string_lossy().to_string();
  if binary.ends_with(".exe") || binary.ends_with(".cmd") || binary.ends_with(".bat") {
    // remove Windows-only extension
    binary.pop();
    binary.pop();
    binary.pop();
    binary.pop();
  }

  map.insert("tauri-binary", binary);
  map.insert("tauri-binary-args", &build_args);
  map.insert(
    "tauri-binary-args-str",
    build_args
      .iter()
      .map(|arg| shell_escape(arg))
      .collect::<Vec<_>>()
      .join(" "),
  );

  let app = match target {
    // Generate Android Studio project
    Target::Android => {
      let _env = super::android::env(non_interactive)?;
      let (config, metadata) =
        super::android::get_config(&app, &tauri_config, &[], &Default::default());
      map.insert("android", &config);

      // Add application_id_suffix to the map for template access
      // The template will access it via a helper or we'll modify template to use root context
      if let Some(suffix) = &tauri_config.bundle.android.debug_application_id_suffix {
        map.insert("android-debug-application-id-suffix", suffix);
      }

      super::android::project::generate(
        &config,
        &metadata,
        (handlebars, map),
        wrapper,
        skip_targets_install,
      )?;
      app
    }
    #[cfg(target_os = "macos")]
    // Generate Xcode project
    Target::Ios => {
      let (config, metadata) =
        super::ios::get_config(&app, &tauri_config, &[], &Default::default(), dirs.tauri)?;
      map.insert("apple", &config);
      super::ios::project::generate(
        &tauri_config,
        &config,
        &metadata,
        (handlebars, map),
        wrapper,
        non_interactive,
        reinstall_deps,
        skip_targets_install,
      )?;
      app
    }
  };

  Report::victory(
    "Project generated successfully!",
    "Make cool apps! 🌻 🐕 🎉",
  )
  .print(wrapper);
  Ok(app)
}

fn handlebars(app: &App) -> (Handlebars<'static>, JsonMap) {
  let mut h = Handlebars::new();
  h.register_escape_fn(handlebars::no_escape);

  h.register_helper("html-escape", Box::new(html_escape));
  h.register_helper("join", Box::new(join));
  h.register_helper("quote-and-join", Box::new(quote_and_join));
  h.register_helper(
    "quote-and-join-colon-prefix",
    Box::new(quote_and_join_colon_prefix),
  );
  h.register_helper("shell-escape", Box::new(shell_escape_helper));
  h.register_helper("snake-case", Box::new(snake_case));
  h.register_helper("escape-kotlin-keyword", Box::new(escape_kotlin_keyword));
  // don't mix these up or very bad things will happen to all of us
  h.register_helper("prefix-path", Box::new(prefix_path));
  h.register_helper("unprefix-path", Box::new(unprefix_path));

  let mut map = JsonMap::default();
  map.insert("app", app);

  (h, map)
}

fn get_str<'a>(helper: &'a Helper) -> &'a str {
  helper
    .param(0)
    .and_then(|v| v.value().as_str())
    .unwrap_or("")
}

fn get_str_array(helper: &Helper, formatter: impl Fn(&str) -> String) -> Option<Vec<String>> {
  helper.param(0).and_then(|v| {
    v.value()
      .as_array()
      .and_then(|arr| arr.iter().map(|val| val.as_str().map(&formatter)).collect())
  })
}

fn html_escape(
  helper: &Helper,
  _: &Handlebars,
  _ctx: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  out
    .write(&handlebars::html_escape(get_str(helper)))
    .map_err(Into::into)
}

/// Quotes a string so it is interpreted as a single word by a POSIX shell.
fn shell_escape(s: &str) -> String {
  if !s.is_empty()
    && s
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || "-_./:@%+=,".contains(c))
  {
    s.to_string()
  } else {
    format!("'{}'", s.replace('\'', r"'\''"))
  }
}

fn shell_escape_helper(
  helper: &Helper,
  _: &Handlebars,
  _: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  out
    .write(&shell_escape(get_str(helper)))
    .map_err(Into::into)
}

fn join(
  helper: &Helper,
  _: &Handlebars,
  _: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  out
    .write(
      &get_str_array(helper, |s| s.to_string())
        .ok_or_else(|| {
          RenderErrorReason::ParamTypeMismatchForName("join", "0".to_owned(), "array".to_owned())
        })?
        .join(", "),
    )
    .map_err(Into::into)
}

fn quote_and_join(
  helper: &Helper,
  _: &Handlebars,
  _: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  out
    .write(
      &get_str_array(helper, |s| format!("{s:?}"))
        .ok_or_else(|| {
          RenderErrorReason::ParamTypeMismatchForName(
            "quote-and-join",
            "0".to_owned(),
            "array".to_owned(),
          )
        })?
        .join(", "),
    )
    .map_err(Into::into)
}

fn quote_and_join_colon_prefix(
  helper: &Helper,
  _: &Handlebars,
  _: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  out
    .write(
      &get_str_array(helper, |s| format!("{:?}", format!(":{s}")))
        .ok_or_else(|| {
          RenderErrorReason::ParamTypeMismatchForName(
            "quote-and-join-colon-prefix",
            "0".to_owned(),
            "array".to_owned(),
          )
        })?
        .join(", "),
    )
    .map_err(Into::into)
}

fn snake_case(
  helper: &Helper,
  _: &Handlebars,
  _: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  use heck::ToSnekCase as _;
  out
    .write(&get_str(helper).to_snek_case())
    .map_err(Into::into)
}

fn escape_kotlin_keyword(
  helper: &Helper,
  _: &Handlebars,
  _: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  let escaped_result = get_str(helper)
    .split('.')
    .map(|s| {
      if KOTLIN_ONLY_KEYWORDS.contains(&s) {
        format!("`{s}`")
      } else {
        s.to_string()
      }
    })
    .collect::<Vec<_>>()
    .join(".");

  out.write(&escaped_result).map_err(Into::into)
}

fn app_root(ctx: &Context) -> std::result::Result<&str, RenderError> {
  let app_root = ctx
    .data()
    .get("app")
    .ok_or_else(|| RenderErrorReason::Other("`app` missing from template data.".to_owned()))?
    .get("root-dir")
    .ok_or_else(|| {
      RenderErrorReason::Other("`app.root-dir` missing from template data.".to_owned())
    })?;
  app_root.as_str().ok_or_else(|| {
    RenderErrorReason::Other("`app.root-dir` contained invalid UTF-8.".to_owned()).into()
  })
}

fn prefix_path(
  helper: &Helper,
  _: &Handlebars,
  ctx: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  out
    .write(
      util::prefix_path(app_root(ctx)?, get_str(helper))
        .to_str()
        .ok_or_else(|| {
          RenderErrorReason::Other(
            "Either the `app.root-dir` or the specified path contained invalid UTF-8.".to_owned(),
          )
        })?,
    )
    .map_err(Into::into)
}

fn unprefix_path(
  helper: &Helper,
  _: &Handlebars,
  ctx: &Context,
  _: &mut RenderContext,
  out: &mut dyn Output,
) -> HelperResult {
  out
    .write(
      util::unprefix_path(app_root(ctx)?, get_str(helper))
        .map_err(|_| {
          RenderErrorReason::Other(
            "Attempted to unprefix a path that wasn't in the app root dir.".to_owned(),
          )
        })?
        .to_str()
        .ok_or_else(|| {
          RenderErrorReason::Other(
            "Either the `app.root-dir` or the specified path contained invalid UTF-8.".to_owned(),
          )
        })?,
    )
    .map_err(Into::into)
}

fn node_script_command(
  binary: PathBuf,
  entry: Option<std::ffi::OsString>,
  cwd: &Path,
  task_dir: &Path,
) -> Option<(std::ffi::OsString, Vec<String>)> {
  log::debug!("Falling back to Node CLI entry script detection");

  let entry = cwd.join(entry?);
  let resolved = entry.canonicalize().ok()?;
  if !resolved.is_file() || !resolved.file_name().is_some_and(|name| name == "tauri.js") {
    return None;
  }

  let entry = relative_to(&entry, task_dir);
  let entry = entry.to_str()?;
  let binary = if binary.is_relative()
    && binary
      .parent()
      .is_some_and(|parent| !parent.as_os_str().is_empty())
  {
    relative_to(&cwd.join(binary), task_dir)
  } else {
    binary
  };
  Some((binary.into_os_string(), vec![entry.to_owned()]))
}

fn relative_to(path: &Path, base: &Path) -> PathBuf {
  if common_path::common_path(path, base).is_some() {
    util::relativize_path(path, base)
  } else {
    path.to_path_buf()
  }
}

/// pnpm's native binary (pnpm >= 11) runs package scripts without setting `PNPM_PACKAGE_NAME`,
/// and `npm_execpath` points at the binary itself, which is not necessarily named `pnpm`
/// (corepack downloads it as `pnpm-native`), so the user agent is what identifies it.
fn is_pnpm_run() -> bool {
  std::env::var("npm_config_user_agent").is_ok_and(|user_agent| user_agent.starts_with("pnpm/"))
}

fn is_pnpm_dlx() -> bool {
  var_os("NODE_PATH")
    .map(PathBuf::from)
    .is_some_and(|node_path| {
      let mut iter = node_path.components().peekable();
      while let Some(c) = iter.next() {
        if c.as_os_str() == "pnpm" && iter.peek().is_some_and(|c| c.as_os_str() == "dlx") {
          return true;
        }
      }
      false
    })
}

#[cfg(test)]
mod tests {
  use super::{
    escape_kotlin_keyword, html_escape, join, prefix_path, quote_and_join,
    quote_and_join_colon_prefix, shell_escape, shell_escape_helper, snake_case, unprefix_path,
  };

  #[test]
  fn shell_escape_words() {
    assert_eq!(shell_escape("cargo"), "cargo");
    assert_eq!(shell_escape("xcode-script"), "xcode-script");
    assert_eq!(
      shell_escape("/Users/me/node_modules/.bin/tauri"),
      "/Users/me/node_modules/.bin/tauri"
    );
    assert_eq!(
      shell_escape("/Users/me/My Projects/tauri"),
      "'/Users/me/My Projects/tauri'"
    );
    assert_eq!(shell_escape("it's $HOME"), r"'it'\''s $HOME'");
    assert_eq!(shell_escape(""), "''");
  }

  fn render_ios_project_yml(binary: &str, args: &[&str]) -> String {
    let mut h = handlebars::Handlebars::new();
    h.register_escape_fn(handlebars::no_escape);
    h.register_helper("html-escape", Box::new(html_escape));
    h.register_helper("join", Box::new(join));
    h.register_helper("quote-and-join", Box::new(quote_and_join));
    h.register_helper(
      "quote-and-join-colon-prefix",
      Box::new(quote_and_join_colon_prefix),
    );
    h.register_helper("shell-escape", Box::new(shell_escape_helper));
    h.register_helper("snake-case", Box::new(snake_case));
    h.register_helper("escape-kotlin-keyword", Box::new(escape_kotlin_keyword));
    h.register_helper("prefix-path", Box::new(prefix_path));
    h.register_helper("unprefix-path", Box::new(unprefix_path));

    let args_str = args
      .iter()
      .map(|arg| shell_escape(arg))
      .collect::<Vec<_>>()
      .join(" ");

    let data = serde_json::json!({
      "app": {
        "name": "test_app",
        "stylized-name": "Test App",
        "identifier": "com.tauri.test",
        "asset-dir": "assets",
        "root-dir": "/tmp/test_app"
      },
      "apple": {
        "ios-version": "14.0",
        "bundle-version-short": "1.0.0",
        "bundle-version": "1",
        "plist-pairs": []
      },
      "file-groups": ["../../src"],
      "ios-valid-archs": ["arm64"],
      "lib-output-file-name": "libapp.a",
      "tauri-binary": binary,
      "tauri-binary-args-str": args_str
    });

    h.render_template(
      include_str!("../../templates/mobile/ios/project.yml"),
      &data,
    )
    .expect("failed to render iOS project.yml template")
  }

  fn extract_build_rust_code_script(project_yml: &str) -> String {
    let lines: Vec<&str> = project_yml.lines().collect();
    let name_idx = lines
      .iter()
      .position(|line| line.trim() == "name: Build Rust Code")
      .expect("missing `name: Build Rust Code` in rendered project.yml");
    let script_idx = (0..name_idx)
      .rev()
      .find(|&i| lines[i].trim() == "- script: |")
      .expect("missing `- script: |` before `name: Build Rust Code`");

    let script_lines = &lines[script_idx + 1..name_idx];
    assert!(
      !script_lines.is_empty(),
      "empty Build Rust Code script block"
    );

    let indent = script_lines
      .iter()
      .filter(|l| !l.trim().is_empty())
      .map(|l| l.len() - l.trim_start().len())
      .min()
      .expect("script block has no non-empty lines");
    assert!(
      indent > 6,
      "script block lines must be indented deeper than `- script: |`"
    );

    script_lines
      .iter()
      .map(|l| if l.len() >= indent { &l[indent..] } else { "" })
      .collect::<Vec<_>>()
      .join("\n")
  }

  #[test]
  fn ios_project_yml_renders_valid_build_script_yaml() {
    for (binary, args) in [
      ("cargo", &["tauri", "ios", "xcode-script"][..]),
      ("npm", &["run", "--", "tauri", "ios", "xcode-script"][..]),
      ("pnpm", &["tauri", "ios", "xcode-script"][..]),
      (
        "/Users/me/My App/node",
        &[
          "../../node_modules/@tauri-apps/cli/tauri.js",
          "ios",
          "xcode-script",
        ][..],
      ),
    ] {
      let rendered = render_ios_project_yml(binary, args);
      assert!(
        !rendered.contains("{{") && !rendered.contains("}}"),
        "rendered project.yml still contains Handlebars delimiters for {binary}"
      );
      let script = extract_build_rust_code_script(&rendered);
      assert!(
        script.contains(&shell_escape(binary)),
        "extracted script missing escaped binary `{binary}`"
      );
    }
  }

  #[cfg(target_os = "macos")]
  mod xcode_script_env_tests {
    use super::{extract_build_rust_code_script, render_ios_project_yml};
    use std::{
      fs,
      os::unix::fs::PermissionsExt,
      path::Path,
      process::{Command, Output},
    };

    const STRIPPED_XCODE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

    fn write_executable(path: &Path, contents: &str) {
      if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
      }
      fs::write(path, contents).unwrap();
      let mut perms = fs::metadata(path).unwrap().permissions();
      perms.set_mode(0o755);
      fs::set_permissions(path, perms).unwrap();
    }

    fn run_build_script(script: &str, cwd: &Path, home: &Path, path_env: &str) -> Output {
      Command::new("/bin/sh")
        .arg("-c")
        .arg(script)
        .current_dir(cwd)
        .env_clear()
        .env("PATH", path_env)
        .env("HOME", home)
        .env("PLATFORM_DISPLAY_NAME", "iOS Simulator")
        .env("SDKROOT", "/sdk")
        .env("FRAMEWORK_SEARCH_PATHS", "/frameworks")
        .env("HEADER_SEARCH_PATHS", "/headers")
        .env("GCC_PREPROCESSOR_DEFINITIONS", "DEBUG=1")
        .env("CONFIGURATION", "debug")
        .env("ARCHS", "arm64")
        .output()
        .expect("failed to execute /bin/sh")
    }

    #[test]
    fn ios_xcode_script_finds_cargo_in_cargo_home() {
      let tmp = tempfile::tempdir().unwrap();
      let home = tmp.path().join("home with spaces");
      let cwd = tmp.path().join("project/src-tauri/gen/apple");
      fs::create_dir_all(&cwd).unwrap();

      write_executable(
        &home.join(".cargo/bin/cargo"),
        "#!/bin/sh\necho \"CARGO_OK:$*\"\n",
      );

      let yml = render_ios_project_yml("cargo", &["tauri", "ios", "xcode-script"]);
      let script = extract_build_rust_code_script(&yml);
      let output = run_build_script(&script, &cwd, &home, STRIPPED_XCODE_PATH);
      let stdout = String::from_utf8_lossy(&output.stdout);
      let stderr = String::from_utf8_lossy(&output.stderr);

      assert!(
        output.status.success(),
        "expected cargo in $HOME/.cargo/bin to be found under stripped Xcode PATH.\nstatus: {}\nstdout: {}\nstderr: {}",
        output.status,
        stdout,
        stderr
      );
      assert!(
        stdout.contains("CARGO_OK:tauri ios xcode-script"),
        "unexpected stdout: {stdout}"
      );
    }

    #[test]
    fn ios_xcode_script_finds_nvm_node_and_npm_with_nvmrc() {
      let tmp = tempfile::tempdir().unwrap();
      let home = tmp.path().join("home with spaces");
      let project_root = tmp.path().join("my app");
      let cwd = project_root.join("src-tauri/gen/apple");
      fs::create_dir_all(&cwd).unwrap();
      fs::write(project_root.join(".nvmrc"), "v22.14.0\n").unwrap();

      write_executable(&home.join(".cargo/bin/cargo"), "#!/bin/sh\necho CARGO_OK\n");

      for ver in ["v20.0.0", "v22.14.0"] {
        let bin_dir = home.join(format!(".nvm/versions/node/{ver}/bin"));
        write_executable(&bin_dir.join("node"), "#!/bin/sh\nexec /bin/sh \"$@\"\n");
        // Use #!/usr/bin/env node to verify `node` itself is on PATH, and invoke `cargo`
        // to verify cargo is also available to the spawned Tauri CLI.
        write_executable(
          &bin_dir.join("npm"),
          &format!(
            "#!/usr/bin/env node\necho \"NVM_NODE={ver}\"\necho \"CARGO=$(cargo)\"\necho \"ARGS=$*\"\n"
          ),
        );
      }

      // Minimal POSIX nvm.sh that walks upward for .nvmrc on `nvm use` and falls back on `nvm use default`.
      write_executable(
        &home.join(".nvm/nvm.sh"),
        r#"
nvm() {
  if [ "$1" = "use" ]; then
    shift
    ver=""
    if [ "$1" = "default" ]; then
      ver="v20.0.0"
    else
      dir="$PWD"
      while [ -n "$dir" ] && [ "$dir" != "/" ]; do
        if [ -f "$dir/.nvmrc" ]; then
          ver="$(cat "$dir/.nvmrc" | tr -d '[:space:]')"
          break
        fi
        dir="$(dirname "$dir")"
      done
    fi
    if [ -n "$ver" ] && [ -d "$NVM_DIR/versions/node/$ver/bin" ]; then
      PATH="$NVM_DIR/versions/node/$ver/bin:$PATH"
      export PATH
      return 0
    fi
    return 1
  fi
}
"#,
      );

      let yml = render_ios_project_yml("npm", &["run", "--", "tauri", "ios", "xcode-script"]);
      let script = extract_build_rust_code_script(&yml);
      let output = run_build_script(&script, &cwd, &home, STRIPPED_XCODE_PATH);
      let stdout = String::from_utf8_lossy(&output.stdout);
      let stderr = String::from_utf8_lossy(&output.stderr);

      assert!(
        output.status.success(),
        "expected NVM node/npm + cargo to be found under stripped Xcode PATH.\nstatus: {}\nstdout: {}\nstderr: {}",
        output.status,
        stdout,
        stderr
      );
      assert!(
        stdout.contains("NVM_NODE=v22.14.0"),
        "expected .nvmrc version v22.14.0 to be selected, got: {stdout}"
      );
      assert!(
        stdout.contains("CARGO=CARGO_OK"),
        "expected cargo to be on PATH for npm script, got: {stdout}"
      );
    }

    #[test]
    fn ios_xcode_script_preserves_existing_path() {
      let tmp = tempfile::tempdir().unwrap();
      let home = tmp.path().join("home");
      let custom_bin = tmp.path().join("custom_bin");
      let cwd = tmp.path().join("project/src-tauri/gen/apple");
      fs::create_dir_all(&cwd).unwrap();

      write_executable(&custom_bin.join("cargo"), "#!/bin/sh\necho CUSTOM_CARGO\n");
      write_executable(
        &custom_bin.join("npm"),
        "#!/bin/sh\necho \"CUSTOM_NPM:$(cargo)\"\n",
      );

      // Decoys in $HOME/.cargo/bin and $HOME/.nvm that MUST NOT override active PATH.
      write_executable(
        &home.join(".cargo/bin/cargo"),
        "#!/bin/sh\necho HOME_CARGO\n",
      );
      write_executable(
        &home.join(".nvm/nvm.sh"),
        "echo NVM_SHOULD_NOT_RUN >&2\nexit 99\n",
      );

      let active_path = format!("{}:{STRIPPED_XCODE_PATH}", custom_bin.display());
      let yml = render_ios_project_yml("npm", &["run", "--", "tauri", "ios", "xcode-script"]);
      let script = extract_build_rust_code_script(&yml);
      let output = run_build_script(&script, &cwd, &home, &active_path);
      let stdout = String::from_utf8_lossy(&output.stdout);
      let stderr = String::from_utf8_lossy(&output.stderr);

      assert!(
        output.status.success(),
        "expected existing PATH to succeed.\nstatus: {}\nstdout: {}\nstderr: {}",
        output.status,
        stdout,
        stderr
      );
      assert!(
        stdout.contains("CUSTOM_NPM:CUSTOM_CARGO"),
        "expected active PATH binaries to win, got stdout={stdout}, stderr={stderr}"
      );
    }

    #[test]
    fn ios_xcode_script_finds_version_manager_shims() {
      let tmp = tempfile::tempdir().unwrap();
      let home = tmp.path().join("home");
      let cwd = tmp.path().join("project/src-tauri/gen/apple");
      fs::create_dir_all(&cwd).unwrap();

      write_executable(&home.join(".cargo/bin/cargo"), "#!/bin/sh\necho CARGO_OK\n");
      write_executable(
        &home.join(".volta/bin/pnpm"),
        "#!/bin/sh\necho \"VOLTA_PNPM:$(cargo)\"\n",
      );
      write_executable(
        &home.join(".local/share/mise/shims/yarn"),
        "#!/bin/sh\necho \"MISE_YARN:$(cargo)\"\n",
      );

      for (bin, expected) in [
        ("pnpm", "VOLTA_PNPM:CARGO_OK"),
        ("yarn", "MISE_YARN:CARGO_OK"),
      ] {
        let yml = render_ios_project_yml(bin, &["tauri", "ios", "xcode-script"]);
        let script = extract_build_rust_code_script(&yml);
        let output = run_build_script(&script, &cwd, &home, STRIPPED_XCODE_PATH);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);

        assert!(
          output.status.success(),
          "expected {bin} shim to be found.\nstatus: {}\nstdout: {}\nstderr: {}",
          output.status,
          stdout,
          stderr
        );
        assert!(
          stdout.contains(expected),
          "expected `{expected}` in stdout, got: {stdout}"
        );
      }
    }
  }
}
