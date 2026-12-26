//! Wayland support through optional runtime tools.
use super::{discovery::DisplayEnv as SessionEnv, DesktopError, Result};
use nova_proto::{DesktopButton, DesktopModifier, ErrorCode, Screen};
use std::{os::unix::fs::PermissionsExt, process::{Command, Stdio}};

fn internal(e: impl std::fmt::Display) -> DesktopError { (ErrorCode::Internal, e.to_string()) }
fn input_unavailable() -> DesktopError { (ErrorCode::Unsupported, "input not supported on this Wayland session".into()) }
pub(super) fn has_tool(name: &str) -> bool {
    std::env::var_os("PATH").map(|path| std::env::split_paths(&path).any(|dir| {
        std::fs::metadata(dir.join(name)).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    })).unwrap_or(false)
}
struct Tools { grim: bool, wtype: bool, ydotool: bool }
impl Tools {
    fn detect(which: impl Fn(&str) -> bool) -> Self { Self { grim: which("grim"), wtype: which("wtype"), ydotool: which("ydotool") } }
    fn keyboard(&self) -> Option<&'static str> { if self.wtype { Some("wtype") } else if self.ydotool { Some("ydotool") } else { None } }
}
fn run(env: &SessionEnv, program: &str, args: &[String]) -> Result<Vec<u8>> {
    run_with_timeout(env, program, args, std::time::Duration::from_secs(10))
}
fn run_with_timeout(env: &SessionEnv, program: &str, args: &[String], timeout: std::time::Duration) -> Result<Vec<u8>> {
    let mut command = Command::new(program);
    env.apply(&mut command);
    command.args(args).stdin(Stdio::null());
    super::linux::run_bytes(&mut command, timeout, 64 * 1024 * 1024).ok_or_else(|| internal(format!("{program} failed or timed out")))
}
fn screenshot_image(env: &SessionEnv) -> Result<image::RgbaImage> {
    if !Tools::detect(has_tool).grim { return Err((ErrorCode::Unsupported, "grim not available".into())); }
    let png = run(env, "grim", &["-".into()])?;
    image::load_from_memory_with_format(&png, image::ImageFormat::Png).map(|i| i.to_rgba8()).map_err(internal)
}
pub(super) fn screen(env: &SessionEnv) -> Option<Screen> {
    let image = screenshot_image(env).ok()?;
    Some(Screen { width: image.width(), height: image.height(), color: "rgba".into(), fps_max: 30 })
}
pub(super) fn screenshot(env: &SessionEnv, display: u32, max: Option<u32>) -> Result<(Vec<u8>, u32, u32)> {
    if display != 0 { return Err((ErrorCode::Invalid, "invalid display".into())); }
    super::encode_screenshot(&screenshot_image(env)?, max)
}
fn ydotool(env: &SessionEnv, args: Vec<String>) -> Result<()> {
    if !Tools::detect(has_tool).ydotool { return Err(input_unavailable()); }
    run(env, "ydotool", &args).map(|_| ())
}
pub(super) fn pointer_move(env: &SessionEnv, x: i32, y: i32) -> Result<()> { ydotool(env, vec!["mousemove".into(), "--absolute".into(), "--".into(), x.to_string(), y.to_string()]) }
pub(super) fn click(env: &SessionEnv, button: DesktopButton, count: u32) -> Result<()> {
    let code = match button { DesktopButton::Left => "0xC0", DesktopButton::Right => "0xC1", DesktopButton::Middle => "0xC2", _ => return Err((ErrorCode::Invalid, "invalid button".into())) };
    for _ in 0..count { ydotool(env, vec!["click".into(), code.into()])?; } Ok(())
}
pub(super) fn scroll(env: &SessionEnv, x: i32, y: i32) -> Result<()> { ydotool(env, vec!["mousemove".into(), "--wheel".into(), "--".into(), x.to_string(), y.to_string()]) }
fn text_with(env: &SessionEnv, text: &str, tools: &Tools, runner: impl FnOnce(&SessionEnv, &str, &[String]) -> Result<Vec<u8>>) -> Result<()> {
    let tool = tools.keyboard().ok_or_else(input_unavailable)?;
    let args = if tool == "wtype" { vec!["--".into(), text.into()] } else { vec!["type".into(), "--".into(), text.into()] };
    runner(env, tool, &args).map(|_| ())
}
pub(super) fn text(env: &SessionEnv, text: &str) -> Result<()> { text_with(env, text, &Tools::detect(has_tool), run) }
pub(super) fn key(env: &SessionEnv, key: &str, modifiers: &[DesktopModifier]) -> Result<()> {
    if !Tools::detect(has_tool).wtype { return Err(input_unavailable()); }
    let mut args = Vec::new();
    let mut names = Vec::new();
    for modifier in modifiers { let name = match modifier { DesktopModifier::Shift => "shift", DesktopModifier::Control => "ctrl", DesktopModifier::Alt => "alt", DesktopModifier::Meta => "logo", _ => return Err((ErrorCode::Invalid, "invalid modifier".into())) }; names.push(name); args.extend(["-M".into(), name.into()]); }
    args.extend(["-k".into(), key.into()]);
    for name in names.into_iter().rev() { args.extend(["-m".into(), name.into()]); }
    run(env, "wtype", &args).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hanging_tool_is_timed_out() {
        let env = SessionEnv::default();
        let start = std::time::Instant::now();
        let result = run_with_timeout(&env, "sh", &["-c".into(), "exec sleep 5".into()], std::time::Duration::from_millis(50));
        assert!(result.is_err());
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn selects_tools_and_reports_missing_input() {
        let tools = Tools::detect(|name| name == "grim" || name == "wtype");
        assert!(tools.grim);
        assert!(tools.wtype);
        assert!(!tools.ydotool);
        assert_eq!(tools.keyboard(), Some("wtype"));
        assert_eq!(Tools::detect(|name| name == "ydotool").keyboard(), Some("ydotool"));
        assert_eq!(Tools::detect(|_| false).keyboard(), None);
        let error = input_unavailable();
        assert_eq!(error, (nova_proto::ErrorCode::Unsupported, "input not supported on this Wayland session".into()));
    }

    #[test]
    fn text_uses_selected_tool_and_forwards_arguments() {
        let env = SessionEnv::default();
        let tools = Tools::detect(|name| name == "wtype");
        let mut called = false;
        text_with(&env, "hello", &tools, |_, program, args| {
            called = true;
            assert_eq!(program, "wtype");
            assert_eq!(args, ["--", "hello"]);
            Ok(Vec::new())
        }).unwrap();
        assert!(called);
        assert_eq!(text_with(&env, "hello", &Tools::detect(|_| false), |_, _, _| panic!("runner invoked")), Err(input_unavailable()));
    }

    #[test]
    fn command_environment_uses_resolved_values_without_process_mutation() {
        let env = SessionEnv { display: None, wayland_display: Some("wayland-7".into()), runtime_dir: Some("/run/user/42".into()), ..Default::default() };
        let mut command = std::process::Command::new("grim");
        env.apply(&mut command);
        let values: Vec<_> = command.get_envs().collect();
        assert!(values.iter().any(|(k,v)| *k == "WAYLAND_DISPLAY" && *v == Some(std::ffi::OsStr::new("wayland-7"))));
        assert!(values.iter().any(|(k,v)| *k == "DISPLAY" && v.is_none()));
    }
}
