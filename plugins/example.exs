// main describes the plugin. The hub calls everything else.
fn main() -> Object {
    ret {
        tools: [
            {
                name: "remember",
                description: "Keeps a text for later sessions.",
                input: { text: "string: What to remember" },
            },
            { name: "recall", description: "Returns everything that was remembered.", reads: true },
        ],
        // Hosts that the plugin may reach with http::get and so on:
        hosts: [],
        // true: call on_done(event) after every task
        done: false,
        // every: 10,   call on_time() every 10 minutes
    };
}

fn remember(input: Object) -> Any | Error {
    let texts = maisbot::load("texts", [])?;
    texts.push(input.text);
    maisbot::store("texts", texts)?;
    ret "remembered";
}

fn recall(input: Object) -> Any | Error {
    ret maisbot::load("texts", []);
}
