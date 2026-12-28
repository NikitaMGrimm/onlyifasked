use futures_util::stream;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
    task::JoinHandle,
};
use twilight_gateway::{CloseFrame, Message as Frame};

use super::*;

type Response = (&'static str, u16, Value);

async fn proxy(responses: Vec<Response>) -> (Rest, JoinHandle<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let http = Client::builder()
        .token("invented".to_owned())
        .proxy(listener.local_addr().unwrap().to_string(), true)
        .build();
    let server = tokio::spawn(async move {
        let mut posted = Value::Null;
        for (request, status, response) in responses {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            let actual = line.trim_end().replace("/api/v10", "");
            if request == "GET /guilds/1/members/*" {
                assert!(actual.starts_with("GET /guilds/1/members/"));
            } else {
                assert_eq!(actual, format!("{request} HTTP/1.1"));
            }
            let mut length = 0;
            loop {
                line.clear();
                assert_ne!(reader.read_line(&mut line).await.unwrap(), 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(size) = line.to_lowercase().strip_prefix("content-length: ") {
                    length = size.trim().parse().unwrap();
                }
            }
            if length > 0 {
                let mut bytes = vec![0; length];
                reader.read_exact(&mut bytes).await.unwrap();
                posted = serde_json::from_slice(&bytes).unwrap();
            }
            let body = response.to_string();
            let reply = format!(
                "HTTP/1.1 {status} Fake\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            reader.get_mut().write_all(reply.as_bytes()).await.unwrap();
        }
        posted
    });
    (Rest::new(http, id("1").unwrap()), server)
}

fn start(rest: Rest, frames: Vec<Frame>) -> Discord {
    Discord::start(rest, stream::iter(frames.into_iter().map(Ok))).unwrap()
}

fn event(kind: &str, data: Value) -> Frame {
    Frame::Text(json!({"op":0,"t":kind,"d":data}).to_string())
}

fn message(id: &str, user: &str) -> Value {
    json!({
        "id":id, "channel_id":"2", "type":0, "timestamp":"2026-03-01T04:05:06.123456+00:00",
        "author":{"id":user}, "content":"invented", "mentions":[], "attachments":[]
    })
}

fn channel() -> Response {
    (
        "GET /channels/2",
        200,
        json!({"id":"2","guild_id":"1","type":0,"parent_id":"57"}),
    )
}

fn bot() -> Response {
    ("GET /users/@me", 200, json!({"id":"9","bot":true}))
}

#[tokio::test]
async fn maps_a_reply_in_a_new_thread_and_ignores_other_guilds() {
    let (rest, _) = proxy(vec![]).await;
    let mut m = message("3", "4");
    m["guild_id"] = json!("1");
    m["member"] = json!({"roles":["8"],"nick":"Robin"});
    m["mentions"] = json!([{"id":"7"}]);
    m["type"] = json!(19);
    m["message_reference"] = json!({"channel_id":"2","message_id":"6"});
    m["referenced_message"] = json!({"author":{"id":"9"}});
    m["attachments"] = json!([{
        "id":"44","filename":"manual.txt","size":8,"content_type":"text/plain",
        "url":"https://cdn.discordapp.com/attachments/44","proxy_url":"unused"
    },{
        "id":"45","filename":"screen.png","size":5000000,"content_type":"image/png",
        "url":"https://cdn.discordapp.com/attachments/45","width":3840,"height":2160,
        "proxy_url":"https://media.discordapp.net/attachments/45?ex=1&"
    }]);
    let chat = start(
        rest,
        vec![
            event("MESSAGE_CREATE", json!({"guild_id":"7"})),
            event(
                "THREAD_CREATE",
                json!({"guild_id":"1","type":11,"id":"2","parent_id":"5","name":"Export fails"}),
            ),
            event("MESSAGE_CREATE", m),
        ],
    );
    let Event::Created { message: m } = chat.next_event().await.unwrap().unwrap() else {
        panic!()
    };
    assert_eq!(
        (&*m.id, &*m.author_id, &*m.guild_id, &*m.channel_id),
        ("3", "4", "1", "2")
    );
    assert_eq!(m.parent_id.as_deref(), Some("5"));
    assert_eq!(m.channel_name.as_deref(), Some("Export fails"));
    assert_eq!(m.author_name.as_deref(), Some("Robin"));
    assert_eq!(m.roles, ["8"]);
    assert_eq!(m.mentions, ["7"]);
    assert_eq!(m.reply_to.as_deref(), Some("6"));
    assert_eq!(m.reply_to_author.as_deref(), Some("9"));
    assert_eq!(m.timestamp.to_string(), "2026-03-01T04:05:06.123456Z");
    assert!(!m.system && !m.bot && !m.webhook);
    assert_eq!(m.attachments[0].name, "manual.txt");
    assert_eq!(m.attachments[0].size, 8);
    assert_eq!(m.attachments[0].content_type.as_deref(), Some("text/plain"));
    assert_eq!(
        m.attachments[1].url,
        "https://media.discordapp.net/attachments/45?ex=1&format=webp&width=1920&height=1080"
    );
}

#[tokio::test]
async fn forum_starter_is_delivered_once_when_thread_arrives_first() {
    let mut starter = message("2", "4");
    let (rest, _) = proxy(vec![
        ("GET /channels/2/messages/2", 200, starter.clone()),
        ("GET /guilds/1/members/4", 200, json!({"roles":[]})),
    ])
    .await;
    starter["guild_id"] = json!("1");
    let chat = start(
        rest,
        vec![
            event(
                "THREAD_CREATE",
                json!({"id":"2","guild_id":"1","type":11,"parent_id":"5","newly_created":true,"last_message_id":"2"}),
            ),
            event("MESSAGE_CREATE", starter),
            event("THREAD_DELETE", json!({"guild_id":"1","id":"2"})),
        ],
    );
    assert!(
        matches!(chat.next_event().await, Ok(Some(Event::Created {message})) if message.parent_id.as_deref()==Some("5") && message.id=="2")
    );
    assert!(
        matches!(chat.next_event().await, Ok(Some(Event::ChannelDeleted {channel_id})) if channel_id=="2")
    );
}

#[tokio::test]
async fn partial_edit_fetches_the_full_snapshot_and_uncached_thread_parent() {
    let mut edited = message("3", "4");
    edited["edited_timestamp"] = json!("2026-03-01T04:05:10Z");
    let (rest, _) = proxy(vec![
        ("GET /channels/2/messages/3",200,edited),
        ("GET /channels/2",200,json!({"id":"2","guild_id":"1","type":11,"parent_id":"5",
            "thread_metadata":{"archived":true,"archive_timestamp":"2026-03-01T04:05:20+00:00","auto_archive_duration":60}})),
        ("GET /guilds/1/members/4",200,json!({"roles":["7"]})),
    ]).await;
    let chat = start(
        rest,
        vec![event(
            "MESSAGE_UPDATE",
            json!({"guild_id":"1","channel_id":"2","id":"3"}),
        )],
    );
    let Event::Edited { message } = chat.next_event().await.unwrap().unwrap() else {
        panic!()
    };
    assert_eq!(message.parent_id.as_deref(), Some("5"));
    assert_eq!(message.roles, ["7"]);
    assert_eq!(message.content, "invented");
    assert_eq!(
        message.edited_at.unwrap().to_string(),
        "2026-03-01T04:05:10Z"
    );
}

#[tokio::test]
async fn only_unknown_message_proves_deletion() {
    let (rest, _) = proxy(vec![
        (
            "GET /channels/2/messages/3",
            404,
            json!({"code":10008,"message":"unknown message"}),
        ),
        (
            "GET /channels/2/messages/4",
            404,
            json!({"code":10003,"message":"unknown channel"}),
        ),
    ])
    .await;
    let chat = start(
        rest,
        vec![event(
            "MESSAGE_UPDATE",
            json!({"guild_id":"1","channel_id":"2","id":"3"}),
        )],
    );
    assert!(
        matches!(chat.next_event().await, Ok(Some(Event::Deleted {message_id,..})) if message_id=="3")
    );
    assert!(matches!(
        chat.message("2", "4").await,
        Err(PortError::Denied)
    ));
}

#[tokio::test]
async fn deletes_remain_ordered_and_a_fatal_close_ends_the_stream() {
    let (rest, _) = proxy(vec![]).await;
    let chat = start(
        rest,
        vec![
            Frame::Close(Some(CloseFrame::new(4009, ""))),
            event("READY", json!({"user":{"id":"9","bot":true}})),
            event(
                "MESSAGE_DELETE",
                json!({"guild_id":"1","channel_id":"2","id":"3"}),
            ),
            event(
                "MESSAGE_DELETE_BULK",
                json!({"guild_id":"1","channel_id":"2","ids":["4","5"]}),
            ),
            event("CHANNEL_DELETE", json!({"guild_id":"1","id":"2"})),
            Frame::Close(Some(CloseFrame::new(4014, "untrusted reason"))),
        ],
    );
    assert!(matches!(chat.next_event().await,Ok(Some(Event::Ready {bot_id})) if bot_id=="9"));
    for expected in ["3", "4", "5"] {
        assert!(
            matches!(chat.next_event().await,Ok(Some(Event::Deleted {channel_id,message_id})) if channel_id=="2" && message_id==expected)
        );
    }
    assert!(
        matches!(chat.next_event().await,Ok(Some(Event::ChannelDeleted {channel_id})) if channel_id=="2")
    );
    assert!(matches!(chat.next_event().await, Err(PortError::Denied)));
    assert!(chat.next_event().await.unwrap().is_none());
}

#[tokio::test]
async fn history_looks_up_each_human_once_per_read_and_never_guesses_roles() {
    let mut webhook = message("8", "11");
    webhook["author"]["bot"] = json!(true);
    webhook["webhook_id"] = json!("37");
    let mut system = message("7", "12");
    system["type"] = json!(21);
    system["message_reference"] = json!({"message_id":"30"});
    let (rest, _) = proxy(vec![
        (
            "GET /channels/2/messages?limit=4",
            200,
            json!([webhook, system, message("6", "4"), message("5", "4")]),
        ),
        channel(),
        ("GET /guilds/1/members/4", 200, json!({"roles":["7"]})),
        (
            "GET /channels/2/messages?limit=1",
            200,
            json!([message("9", "4")]),
        ),
        (
            "GET /guilds/1/members/4",
            404,
            json!({"code":10008,"message":"wrong resource"}),
        ),
    ])
    .await;
    let chat = start(rest, vec![]);
    let history = chat.recent("2", 4).await.unwrap();
    assert_eq!(
        history.iter().map(|m| &*m.id).collect::<Vec<_>>(),
        ["5", "6", "7", "8"]
    );
    assert_eq!(history[0].roles, ["7"]);
    assert_eq!(history[1].roles, ["7"]);
    assert!(history[0].parent_id.is_none());
    assert!(history[2].system && history[2].reply_to.is_none());
    assert!(history[3].webhook && history[3].bot);
    assert!(matches!(chat.recent("2", 1).await, Err(PortError::Denied)));
}

#[tokio::test]
async fn reply_requires_its_target_and_disables_mentions_and_embeds() {
    let (rest, server) = proxy(vec![
        channel(),
        ("POST /channels/2/messages", 200, json!({"id":"6"})),
    ])
    .await;
    let chat = start(rest, vec![]);
    assert_eq!(
        chat.reply("2", "3", "@everyone", "oia-4").await.unwrap(),
        "6"
    );
    assert_eq!(
        server.await.unwrap(),
        json!({
            "content":"@everyone","allowed_mentions":{"parse":[],"replied_user":false},"flags":4,
            "message_reference":{"message_id":"3","channel_id":"2","fail_if_not_exists":true},
            "nonce":"oia-4","enforce_nonce":true
        })
    );
}

#[tokio::test]
async fn recovery_matches_our_reference_without_a_nonce_or_an_echoed_nonce() {
    let mut reply = message("6", "9");
    reply["type"] = json!(19);
    reply["message_reference"] = json!({"message_id":"3","channel_id":"2"});
    let mut stranger = reply.clone();
    stranger["author"]["id"] = json!("5");
    stranger["id"] = json!("7");
    stranger["nonce"] = json!("oia-4");
    let mut echo = message("8", "9");
    echo["nonce"] = json!("oia-4");
    let (rest, _) = proxy(vec![
        channel(),
        bot(),
        (
            "GET /channels/2/messages?limit=100",
            200,
            json!([stranger, reply]),
        ),
        ("GET /channels/2/messages?limit=100", 200, json!([echo])),
    ])
    .await;
    let chat = start(rest, vec![]);
    assert_eq!(
        chat.find_reply("2", "3", "oia-4").await.unwrap().as_deref(),
        Some("6")
    );
    assert_eq!(
        chat.find_reply("2", "3", "oia-4").await.unwrap().as_deref(),
        Some("8")
    );
}

#[tokio::test]
async fn preflight_uses_member_overwrites_and_thread_parent_permissions() {
    let (rest, _) = proxy(vec![
        bot(),
        ("GET /applications/@me", 200, json!({"flags":524288})),
        (
            "GET /guilds/1",
            200,
            json!({
                "owner_id":"33","roles":[
                    {"id":"1","permissions":"66560"},
                    {"id":"7","permissions":"2048"}
                ]
            }),
        ),
        ("GET /guilds/1/members/9", 200, json!({"roles":["7"]})),
        (
            "GET /channels/2",
            200,
            json!({"id":"2","type":0,"guild_id":"1","permission_overwrites":[
                {"type":1,"id":"9","allow":"0","deny":"65536"}
            ]}),
        ),
        (
            "GET /channels/3",
            200,
            json!({"id":"3","type":11,"guild_id":"1","parent_id":"5"}),
        ),
        (
            "GET /channels/5",
            200,
            json!({"id":"5","type":15,"guild_id":"1","permission_overwrites":[
                {"type":0,"id":"7","allow":"274877906944","deny":"2048"}
            ]}),
        ),
        (
            "GET /channels/4",
            403,
            json!({"code":50001,"message":"private"}),
        ),
    ])
    .await;
    let report = preflight::check(
        &rest,
        vec![id("2").unwrap(), id("3").unwrap(), id("4").unwrap()],
    )
    .await
    .unwrap();
    assert!(report.in_guild && report.message_content);
    assert_eq!(report.bot_id, "9");
    let [text, thread, hidden] = report.channels.as_slice() else {
        panic!()
    };
    assert!(text.view && text.send && !text.read_history && !text.send_in_threads);
    assert!(thread.view && thread.read_history && thread.send && thread.send_in_threads);
    assert!(!hidden.view && !hidden.read_history && !hidden.send && !hidden.send_in_threads);
}

#[tokio::test]
async fn preflight_separates_bad_token_from_missing_intent_and_guild() {
    let (rest, _) = proxy(vec![(
        "GET /users/@me",
        401,
        json!({"code":0,"message":"private"}),
    )])
    .await;
    assert!(matches!(
        preflight::check(&rest, vec![]).await,
        Err(PortError::Denied)
    ));
    let (rest, _) = proxy(vec![
        bot(),
        ("GET /applications/@me", 200, json!({"flags":0})),
        (
            "GET /guilds/1",
            404,
            json!({"code":10004,"message":"unknown guild"}),
        ),
    ])
    .await;
    let report = preflight::check(&rest, vec![id("2").unwrap()])
        .await
        .unwrap();
    assert!(!report.in_guild && !report.message_content && !report.channels[0].view);
}

#[tokio::test]
async fn refuses_untrusted_or_oversized_downloads_before_connecting() {
    let (rest, _) = proxy(vec![]).await;
    let chat = start(rest, vec![]);
    let mut file = Attachment {
        name: "notes".to_owned(),
        id: "7".to_owned(),
        url: String::new(),
        size: 3,
        content_type: None,
        file: None,
    };
    for bad in [
        "http://cdn.discordapp.com/attachments/2/7",
        "https://cdn.discordapp.com.example.invalid/attachments/2/7",
        "https://cdn.discordapp.com@127.0.0.1/notes",
        "https://user@media.discordapp.net/notes",
        "https://media.discordapp.net:8080/notes",
    ] {
        file.url = bad.to_owned();
        assert_eq!(chat.download(&file, 4).await, Err(PortError::Denied));
    }
    file.url = "https://cdn.discordapp.com/attachments/2/7/notes".to_owned();
    assert_eq!(chat.download(&file, 2).await, Err(PortError::TooLarge));
}

#[tokio::test]
async fn streamed_downloads_reject_redirects_partial_files_and_excess_bytes() {
    let (rest, _) = proxy(vec![]).await;
    let chat = start(rest, vec![]);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/notes", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        for response in [
            "302 Found\r\nLocation: /other\r\nContent-Length: 0\r\n\r\n",
            "206 Partial Content\r\nContent-Length: 1\r\n\r\na",
            "200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nab\r\n2\r\ncd\r\n0\r\n\r\n",
            "200 OK\r\nContent-Length: 1\r\n\r\na",
            "200 OK\r\nContent-Length: 3\r\n\r\nabc",
            "200 OK\r\nContent-Length: 2\r\n\r\nab",
            "200 OK\r\nContent-Length: 3\r\n\r\nab",
        ] {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 1024];
            assert_ne!(socket.read(&mut request).await.unwrap(), 0);
            socket
                .write_all(format!("HTTP/1.1 {response}").as_bytes())
                .await
                .unwrap();
        }
    });
    for (kind, expected) in [
        ("text/plain", Err(PortError::Denied)),
        ("text/plain", Err(PortError::Denied)),
        ("text/plain", Err(PortError::TooLarge)),
        ("text/plain", Err(PortError::Invalid)),
        ("text/plain", Ok(b"abc".to_vec())),
        // Discord sends another format than it lists, so the size differs.
        ("image/webp", Ok(b"ab".to_vec())),
        ("image/webp", Err(PortError::Unavailable)),
    ] {
        let file = Attachment {
            name: "notes".to_owned(),
            id: "7".to_owned(),
            url: String::new(),
            size: 3,
            content_type: Some(kind.to_owned()),
            file: None,
        };
        let response = chat.cdn.get(&url).send().await.unwrap();
        assert_eq!(read_attachment(response, &file, 3).await, expected);
    }
    server.await.unwrap();
}

#[tokio::test]
async fn verifies_guild_for_minimal_edits_and_reuses_startup_threads() {
    let (rest, _) = proxy(vec![
        (
            "GET /channels/10",
            200,
            json!({"guild_id":"11","id":"10","type":0}),
        ),
        ("GET /channels/2/messages/3", 200, message("3", "4")),
        ("GET /guilds/1/members/4", 200, json!({"roles":[]})),
    ])
    .await;
    let chat = start(
        rest,
        vec![
            event(
                "GUILD_CREATE",
                json!({"id":"1","threads":[{"id":"2","type":11,"parent_id":"5"}]}),
            ),
            event("MESSAGE_UPDATE", json!({"channel_id":"10","id":"12"})),
            event("MESSAGE_UPDATE", json!({"channel_id":"2","id":"3"})),
        ],
    );
    assert!(
        matches!(chat.next_event().await, Ok(Some(Event::Edited { message })) if message.parent_id.as_deref() == Some("5"))
    );
}

#[tokio::test]
async fn starter_before_thread_uses_the_fetched_parent_without_duplication() {
    let (rest, _) = proxy(vec![(
        "GET /channels/2",
        200,
        json!({"guild_id":"1","id":"2","type":11,"parent_id":"5"}),
    )])
    .await;
    let mut m = message("2", "4");
    m["guild_id"] = json!("1");
    m["member"] = json!({"roles":[]});
    let chat = start(
        rest,
        vec![
            event("MESSAGE_CREATE", m),
            event(
                "THREAD_CREATE",
                json!({"id":"2","guild_id":"1","type":11,"parent_id":"5","newly_created":true,"last_message_id":"2"}),
            ),
            Frame::Close(Some(CloseFrame::new(4004, ""))),
        ],
    );
    assert!(
        matches!(chat.next_event().await, Ok(Some(Event::Created { message })) if message.parent_id.as_deref() == Some("5"))
    );
    assert!(matches!(chat.next_event().await, Err(PortError::Denied)));
}

#[tokio::test]
async fn recovery_pages_back_to_the_target_without_resolving_member_roles() {
    let page: Vec<_> = (10..110)
        .rev()
        .map(|n| message(&n.to_string(), "4"))
        .collect();
    let mut reply = message("6", "9");
    reply["type"] = json!(19);
    reply["message_reference"] = json!({"message_id":"3"});
    let (rest, _) = proxy(vec![
        channel(),
        bot(),
        ("GET /channels/2/messages?limit=100", 200, json!(page)),
        (
            "GET /channels/2/messages?before=10&limit=100",
            200,
            json!([reply]),
        ),
    ])
    .await;
    let chat = start(rest, vec![]);
    assert_eq!(
        chat.find_reply("2", "3", "oia-4").await.unwrap().as_deref(),
        Some("6")
    );
}

#[tokio::test]
async fn resume_preserves_the_stream_but_a_session_gap_is_an_error() {
    let (rest, _) = proxy(vec![]).await;
    let ready = event("READY", json!({"user":{"id":"9","bot":true}}));
    let chat = start(
        rest,
        vec![
            ready.clone(),
            Frame::Close(None),
            event("RESUMED", json!({})),
            event(
                "MESSAGE_DELETE",
                json!({"guild_id":"1","channel_id":"2","id":"3"}),
            ),
            Frame::Close(None),
            ready,
        ],
    );
    assert!(matches!(
        chat.next_event().await,
        Ok(Some(Event::Ready { .. }))
    ));
    assert!(matches!(
        chat.next_event().await,
        Ok(Some(Event::Deleted { .. }))
    ));
    assert!(matches!(
        chat.next_event().await,
        Err(PortError::Unavailable)
    ));
}

#[tokio::test]
async fn a_full_history_including_departed_authors_fits_the_lookup_deadline() {
    let history: Vec<_> = (1..=100)
        .map(|i| message(&i.to_string(), &i.to_string()))
        .collect();
    let mut replies = vec![
        ("GET /channels/2/messages?limit=100", 200, json!(history)),
        channel(),
    ];
    replies.push((
        "GET /guilds/1/members/*",
        404,
        json!({"code":10007,"message":"unknown member"}),
    ));
    replies.extend((1..100).map(|_| ("GET /guilds/1/members/*", 200, json!({"roles":["7"]}))));
    let (rest, server) = proxy(replies).await;
    let history = start(rest, vec![]).recent("2", 100).await.unwrap();
    assert_eq!(history.len(), 100);
    assert_eq!(history.iter().filter(|m| m.roles == ["7"]).count(), 99);
    assert_eq!(history.iter().filter(|m| m.roles.is_empty()).count(), 1);
    server.await.unwrap();
}

#[tokio::test]
async fn an_edit_by_a_departed_author_does_not_end_the_stream() {
    let (rest, _) = proxy(vec![
        ("GET /channels/2/messages/3", 200, message("3", "4")),
        channel(),
        (
            "GET /guilds/1/members/4",
            404,
            json!({"code":10007,"message":"unknown member"}),
        ),
    ])
    .await;
    let data = json!({"guild_id":"1","channel_id":"2","id":"3"});
    let chat = start(
        rest,
        vec![
            event("MESSAGE_UPDATE", data.clone()),
            event("MESSAGE_DELETE", data),
        ],
    );
    assert!(
        matches!(chat.next_event().await, Ok(Some(Event::Edited {message})) if message.roles.is_empty())
    );
    assert!(matches!(
        chat.next_event().await,
        Ok(Some(Event::Deleted { .. }))
    ));
}

#[test]
fn a_channel_that_is_off_needs_no_permissions() {
    let channels = serde_json::from_value(json!({"default":"mention","2":"off","3":"filter"}));
    let watched = preflight::watched(&channels.unwrap()).ok().unwrap();
    assert_eq!(watched, [id("3").unwrap()]);
}
