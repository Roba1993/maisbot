// Sends a message to a phone or computer when a task ends, over https://ntfy.sh or a server like it.
// Key of the plugin: the name of your topic. Choose one that nobody can guess.
fn main() -> Object {
    ret { hosts: ["ntfy.sh"], done: true };
}

fn on_done(event: Object) -> Any | Error {
    if event.state == "stopped" { ret; }
    let topic = maisbot::key();
    if topic is None { ret Error("NoKey", "enter the name of your topic as the key", None); }
    // Only the name of the session leaves the hub, not what the agent wrote.
    let text = f"{event.project}, {event.title}: {event.state}";
    let response = http::post(f"https://ntfy.sh/{topic}", { body: text })?;
    if !response.ok() { ret Error("Refused", f"the server answers with status {response.status}", None); }
}
