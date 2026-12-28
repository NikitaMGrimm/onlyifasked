# Your own decision model

[server.py](server.py) scores messages by looking for a question mark or the word
"broken". Replace its `score` function with your own model.

```sh
python3 examples/decision-model/server.py
```

Use it in your settings:

```toml
[filter]
provider = "http"
base_url = "http://127.0.0.1:8080/score"
threshold = 0.6
```

`onlyifasked replay conversation.jsonl --scores` shows the score of each message.
[The format](../../docs/design.md#filter) works in any language.
