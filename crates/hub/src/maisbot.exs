//! What plugins can do with the hub.

/// Returns the key that was entered for the plugin, or None.
fn key() -> String | None { ret Host::call("maisbot.key"); }

/// Returns the value that `store` kept under this name, or `otherwise` if there is none.
///
/// ```exs
/// fn main() -> Any | Error { ret maisbot::load("runs", 0)? + 1; }
/// ```
fn load(name: String, otherwise: Any) -> Any | Error {
    let value = Host::call("maisbot.load", name);
    if value is None { ret otherwise; }
    ret value;
}

/// Keeps a value for later calls, also after a restart. None removes it.
fn store(name: String, value: Any) -> Unit | Error {
    if value is Error { ret value; }
    Host::call("maisbot.store", { name: name, value: value })?;
    ret;
}

/// Runs a shell command in the VM of the session. Returns an Object with `code` and `output`.
///
/// Works in tools and in `on_done`, not in `on_time`, which belongs to no session.
fn run(command: String) -> Object | Error { ret Host::call("maisbot.run", command); }

/// Uses one of the hub's own tools, such as "create_session" or "send_message", in your name.
///
/// ```exs
/// fn main() -> Any | Error { ret maisbot::call("overview", {}); }
/// ```
fn call(tool: String, input: Object) -> String | Error {
    ret Host::call("maisbot.call", { tool: tool, input: input });
}

/// Writes a line to the log of the plugin. An Error is written with its message.
fn log(value: Any) -> Unit | Error {
    if value is Error { value = value.kind() + ": " + value.message(); }
    Host::call("maisbot.log", value)?;
    ret;
}
