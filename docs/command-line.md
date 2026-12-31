# Command line

`maisbot` runs on any computer that reaches the hub and can do everything that the interface can, except for voice:

```bash
cargo install --path crates/cli
```

```bash
maisbot login https://maisbot.example.com
```

It shows a code that you enter in the browser under *Settings, Access*. Afterwards, for example:

```bash
maisbot new Shop checkout
```

```bash
maisbot turn checkout claude "Write tests for the discount codes"
```

```bash
maisbot console checkout
```

```bash
maisbot screen checkout open "cargo run" click 200 100 picture screen.jpg
```

```bash
maisbot move checkout laptop
```

```bash
maisbot chat claude "What is a monad?"
```

`maisbot help` lists everything else, also for projects, AIs, tools and access. Keys are never arguments; `--key` asks for
them or reads them from the input.

Changes that need your passkey, such as connecting a device or logging in an AI, show a page and a code. Open the page in
a browser that knows your passkey, compare the code and confirm. This then holds for five minutes. The app does the same.
Only passkeys themselves are always created in a browser.
