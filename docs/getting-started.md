# Getting started

## 1. Create the Discord bot

1. Create an application in the
   [Discord developer portal](https://discord.com/developers/applications).
2. On the **Bot** page, select **Reset Token** and save the token.
3. On the same page, turn on **Message Content Intent**.
4. Invite the bot with this link. Replace `APPLICATION_ID` with the ID from the
   **General Information** page.

   ```text
   https://discord.com/oauth2/authorize?client_id=APPLICATION_ID&scope=bot&permissions=274877975552
   ```

   The bot can then view channels, read their history, and send messages there
   and in threads.

## 2. Create a folder

```sh
onlyifasked init my-community
```

Replace the sample content with your own:

| File | Content |
| --- | --- |
| `onlyifasked.toml` | Settings, no secrets |
| `instructions.md` | The bot's tone and what it leaves to staff |
| `knowledge/` | Your docs as Markdown or plain text. `about-this-bot.md` lets the bot say what it runs on. Delete it if you don't want that. |
| `sources/` | Optional: more text to search, such as your code |
| `notes/` | Optional: news the bot uses right away, such as an outage |
| `improve.md` | Rules for [reviews](improving.md), which are off at first |
| `data/` | The database |

## 3. Fill in the settings

Turn on **Settings → Advanced → Developer Mode** in Discord. You can then
right-click a server, channel or role to copy its ID.

```toml
[discord]
guild = "your server ID"
token_env = "DISCORD_TOKEN"
staff_roles = ["your moderator role ID"]

[channels]
default = "off"
"your support channel ID" = "filter"
```

Then choose the models. `[filter]` runs often, so use a small, cheap one.
`[agent]` writes the answers, so use a better one.
[Settings](configuration.md) lists every option.

## 4. Set the secrets

```sh
export DISCORD_TOKEN='...'
export FILTER_API_KEY='...'
export AGENT_API_KEY='...'
```

To read one from a file, set `DISCORD_TOKEN_FILE=/path/to/file` instead.

## 5. Start a dry run

```sh
onlyifasked check my-community
onlyifasked run my-community
```

`check` tests the Discord permissions and asks each model one short question.

## 6. Read the drafts, then go live

```sh
onlyifasked log --replies my-community
```

Fix wrong answers in `knowledge/` or `instructions.md`. If the bot answers too
much, raise `threshold` under `[filter]`. If it misses questions, lower it.

When you like the drafts, set `mode = "live"` and restart the bot.

## Run it in a container

```sh
docker run -d --name onlyifasked --restart unless-stopped \
  --read-only --tmpfs /tmp \
  --env DISCORD_TOKEN --env FILTER_API_KEY --env AGENT_API_KEY \
  -v "$PWD/my-community:/community:ro" \
  -v onlyifasked-data:/community/data \
  ghcr.io/nikitamgrimm/onlyifasked:0.1

docker exec onlyifasked /onlyifasked log --replies /community
```

For [reviews](improving.md), leave out `:ro`.
[Custom agents](custom-agents.md) need Docker themselves, so run the bot
directly on the host for those.
