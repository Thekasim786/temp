//! The part of the Debug Adapter Protocol we use, written from the specification.
//!
//! Everything an adapter sends is untrusted: fields are optional wherever the
//! specification allows it (and some where adapters are known to leave them out), so
//! one adapter's quirk does not fail a whole response.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A request: its command name, arguments and response body.
pub trait Request {
    const COMMAND: &'static str;
    type Arguments: Serialize;
    type Response: DeserializeOwned;
}

macro_rules! request {
    ($name:ident, $command:literal, $args:ty, $response:ty) => {
        pub enum $name {}
        impl Request for $name {
            const COMMAND: &'static str = $command;
            type Arguments = $args;
            type Response = $response;
        }
    };
}

request!(Initialize, "initialize", InitializeArguments, Capabilities);
request!(
    SetBreakpoints,
    "setBreakpoints",
    SetBreakpointsArguments,
    SetBreakpointsResponse
);
request!(
    SetExceptionBreakpoints,
    "setExceptionBreakpoints",
    SetExceptionBreakpointsArguments,
    Value
);
request!(ConfigurationDone, "configurationDone", Empty, Value);
request!(Threads, "threads", Empty, ThreadsResponse);
request!(
    StackTrace,
    "stackTrace",
    StackTraceArguments,
    StackTraceResponse
);
request!(Scopes, "scopes", FrameArguments, ScopesResponse);
request!(
    Variables,
    "variables",
    VariablesArguments,
    VariablesResponse
);
request!(Continue, "continue", ThreadArguments, Value);
request!(Next, "next", ThreadArguments, Value);
request!(StepIn, "stepIn", ThreadArguments, Value);
request!(StepOut, "stepOut", ThreadArguments, Value);
request!(Pause, "pause", ThreadArguments, Value);
request!(Evaluate, "evaluate", EvaluateArguments, EvaluateResponse);
request!(Disconnect, "disconnect", DisconnectArguments, Value);
request!(Terminate, "terminate", TerminateArguments, Value);
request!(SourceRequest, "source", SourceArguments, SourceResponse);

#[derive(Clone, Debug, Default, Serialize)]
pub struct Empty {}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InitializeArguments {
    #[serde(rename = "clientID")]
    pub client_id: String,
    pub client_name: String,
    #[serde(rename = "adapterID")]
    pub adapter_id: String,
    pub locale: String,
    pub lines_start_at1: bool,
    pub columns_start_at1: bool,
    pub path_format: String,
    pub supports_variable_type: bool,
    pub supports_variable_paging: bool,
    pub supports_run_in_terminal_request: bool,
    pub supports_memory_references: bool,
    pub supports_progress_reporting: bool,
    pub supports_invalidated_event: bool,
    pub supports_start_debugging_request: bool,
}

impl InitializeArguments {
    pub fn new(adapter_id: &str) -> Self {
        Self {
            client_id: "knurl".into(),
            client_name: "Knurl".into(),
            adapter_id: adapter_id.into(),
            locale: "en".into(),
            lines_start_at1: true,
            columns_start_at1: true,
            path_format: "path".into(),
            supports_variable_type: true,
            supports_variable_paging: false,
            supports_run_in_terminal_request: true,
            supports_memory_references: false,
            supports_progress_reporting: false,
            supports_invalidated_event: false,
            supports_start_debugging_request: true,
        }
    }
}

/// What the adapter can do (the subset we act on).
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Capabilities {
    pub supports_configuration_done_request: bool,
    pub supports_conditional_breakpoints: bool,
    pub supports_hit_conditional_breakpoints: bool,
    pub supports_log_points: bool,
    pub supports_terminate_request: bool,
    pub supports_restart_request: bool,
    pub support_terminate_debuggee: bool,
    pub supports_evaluate_for_hovers: bool,
    pub supports_set_variable: bool,
    pub exception_breakpoint_filters: Vec<ExceptionBreakpointsFilter>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExceptionBreakpointsFilter {
    pub filter: String,
    pub label: String,
    pub default: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Source {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Non-zero when the source's text must be asked for with the `source` request
    /// (code the adapter made up, or that has no file).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_reference: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub presentation_hint: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBreakpoint {
    pub line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hit_condition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_message: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SetBreakpointsArguments {
    pub source: Source,
    pub breakpoints: Vec<SourceBreakpoint>,
    /// The older form of `breakpoints`, still read by some adapters.
    pub lines: Vec<u32>,
    pub source_modified: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct SetBreakpointsResponse {
    pub breakpoints: Vec<Breakpoint>,
}

/// A breakpoint as the adapter placed it.
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Breakpoint {
    pub id: Option<i64>,
    pub verified: bool,
    pub message: Option<String>,
    pub source: Option<Source>,
    pub line: Option<u32>,
}

#[derive(Clone, Debug, Serialize)]
pub struct SetExceptionBreakpointsArguments {
    pub filters: Vec<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ThreadsResponse {
    pub threads: Vec<Thread>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct Thread {
    pub id: i64,
    pub name: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StackTraceArguments {
    pub thread_id: i64,
    pub start_frame: u32,
    pub levels: u32,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StackTraceResponse {
    pub stack_frames: Vec<StackFrame>,
    pub total_frames: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StackFrame {
    pub id: i64,
    pub name: String,
    pub source: Option<Source>,
    /// 1-based; 0 when the frame has no source position.
    pub line: u32,
    pub column: u32,
    pub presentation_hint: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FrameArguments {
    pub frame_id: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ScopesResponse {
    pub scopes: Vec<Scope>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Scope {
    pub name: String,
    pub variables_reference: i64,
    /// Fetching it is slow: shown collapsed.
    pub expensive: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct VariablesArguments {
    pub variables_reference: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct VariablesResponse {
    pub variables: Vec<Variable>,
}

#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Variable {
    pub name: String,
    pub value: String,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    /// Non-zero when it has children (fetched with `variables`).
    pub variables_reference: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ThreadArguments {
    pub thread_id: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EvaluateArguments {
    pub expression: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<i64>,
    /// "repl", "watch" or "hover".
    pub context: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct EvaluateResponse {
    pub result: String,
    #[serde(rename = "type")]
    pub kind: Option<String>,
    pub variables_reference: i64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DisconnectArguments {
    pub restart: bool,
    pub terminate_debuggee: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminateArguments {
    pub restart: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceArguments {
    pub source: Source,
    pub source_reference: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SourceResponse {
    pub content: String,
    pub mime_type: Option<String>,
}

// ---------------------------------------------------------------- events

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct StoppedEvent {
    pub reason: String,
    pub description: Option<String>,
    pub thread_id: Option<i64>,
    pub all_threads_stopped: bool,
    pub text: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ContinuedEvent {
    pub thread_id: Option<i64>,
    /// Absent means all threads (the common case for adapters that leave it out).
    pub all_threads_continued: Option<bool>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct OutputEvent {
    pub category: Option<String>,
    pub output: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ExitedEvent {
    pub exit_code: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ThreadEvent {
    pub reason: String,
    pub thread_id: i64,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct BreakpointEvent {
    pub reason: String,
    pub breakpoint: Breakpoint,
}

/// The adapter's `runInTerminal` request: start the program in a terminal.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct RunInTerminalArguments {
    /// "integrated" or "external".
    pub kind: Option<String>,
    pub title: Option<String>,
    pub cwd: String,
    pub args: Vec<String>,
    /// Values of `null` remove the variable.
    pub env: Option<serde_json::Map<String, Value>>,
}

/// The adapter's `startDebugging` request: debug something the session started, in a
/// session of its own.
#[derive(Clone, Debug, Deserialize)]
pub struct StartDebuggingArguments {
    pub configuration: serde_json::Map<String, Value>,
    /// "launch" or "attach".
    pub request: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_and_odd_replies_still_decode() {
        let frames: StackTraceResponse = serde_json::from_value(serde_json::json!({
            "stackFrames": [
                {"id": 1, "name": "main", "line": 3, "column": 1,
                 "source": {"path": "/a.py", "sourceReference": 0}},
                {"id": 2, "name": "<module>"},
            ],
            "extra": true,
        }))
        .unwrap();
        assert_eq!(frames.stack_frames.len(), 2);
        assert_eq!(frames.stack_frames[1].line, 0);
        let caps: Capabilities = serde_json::from_value(serde_json::json!({
            "supportsConfigurationDoneRequest": true,
            "exceptionBreakpointFilters": [{"filter": "raised", "label": "Raised", "default": false}],
        }))
        .unwrap();
        assert!(caps.supports_configuration_done_request);
        assert_eq!(caps.exception_breakpoint_filters[0].filter, "raised");
        let var: Variable =
            serde_json::from_value(serde_json::json!({"name": "x", "value": "1", "type": "int"}))
                .unwrap();
        assert_eq!(var.kind.as_deref(), Some("int"));
    }

    #[test]
    fn arguments_use_the_protocol_names() {
        let v = serde_json::to_value(InitializeArguments::new("debugpy")).unwrap();
        assert_eq!(v["clientID"], "knurl");
        assert_eq!(v["adapterID"], "debugpy");
        assert_eq!(v["linesStartAt1"], true);
        assert_eq!(v["supportsRunInTerminalRequest"], true);
        assert_eq!(v["supportsStartDebuggingRequest"], true);
        let v = serde_json::to_value(SourceBreakpoint {
            line: 4,
            condition: Some("x > 1".into()),
            hit_condition: None,
            log_message: None,
        })
        .unwrap();
        assert_eq!(v, serde_json::json!({"line": 4, "condition": "x > 1"}));
    }
}
