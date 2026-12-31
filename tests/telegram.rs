//! Exercise the real listener against a loopback Bot API. Each request is a barrier:
//! hold a long poll open while the owner works locally or another host gets a command.
mod support;

use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    process::{Child, Stdio},
    time::{Duration, Instant, UNIX_EPOCH},
};
use support::World;

struct Host {
    child: Child,
    listener: TcpListener,
}

impl Drop for Host {
    fn drop(&mut self) {
        self.child.kill().ok();
        self.child.wait().unwrap();
    }
}

struct Request {
    stream: TcpStream,
    method: String,
    args: Value,
}

impl Request {
    fn respond(mut self, result: Value) {
        let json = json!({"ok": true, "result": result}).to_string();
        write!(
            self.stream,
            "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{json}",
            json.len()
        )
        .unwrap();
    }
}

impl Host {
    fn start(world: &World, name: &str) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let settings = format!(
            "bot: {name}\nchat: -1001234567890\nreports: -999\nowners: [456]\nprojects: {{app: toy}}\n"
        );
        fs::write(world.path("mk4/telegram.yaml"), settings).unwrap();
        let mut child = world
            .command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
            .args(["telegram", "--local-api-port", &port.to_string()])
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        writeln!(child.stdin.take().unwrap(), "123:secret-{name}").unwrap();
        let mut host = Self { child, listener };
        host.request("getMe")
            .respond(json!({"id":123, "username":name}));
        host
    }

    fn next(&mut self) -> Request {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut stream = loop {
            if let Ok((stream, _)) = self.listener.accept() {
                break stream;
            }
            assert!(self.child.try_wait().unwrap().is_none(), "Listener stopped");
            assert!(Instant::now() < deadline, "No Bot API request");
            std::thread::sleep(Duration::from_millis(10));
        };
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        let mut input = BufReader::new(&mut stream);
        let mut path = String::new();
        input.read_line(&mut path).unwrap();
        let method = path
            .split_whitespace()
            .nth(1)
            .unwrap()
            .rsplit('/')
            .next()
            .unwrap()
            .to_owned();
        let mut len = 0;
        for header in input.by_ref().lines() {
            let header = header.unwrap().to_lowercase();
            if header.is_empty() {
                break;
            }
            if let Some(size) = header.strip_prefix("content-length:") {
                len = size.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; len];
        input.read_exact(&mut body).unwrap();
        Request {
            stream,
            method,
            args: serde_json::from_slice(&body).unwrap(),
        }
    }

    fn request(&mut self, method: &str) -> Request {
        let request = self.next();
        assert_eq!(request.method, method, "{}", request.args);
        request
    }

    fn poll(&mut self, offset: i64, updates: Value) {
        let request = self.request("getUpdates");
        assert_eq!(request.args["offset"], offset);
        request.respond(updates);
    }

    fn sent(&mut self, reply: Option<i64>, contains: &str) {
        let request = self.request("sendMessage");
        assert_eq!(
            request.args["chat_id"],
            if reply.is_some() {
                -1001234567890_i64
            } else {
                -999
            }
        );
        assert_eq!(
            request.args["reply_parameters"]["message_id"].as_i64(),
            reply
        );
        let text = request.args["text"].as_str().unwrap();
        assert!(text.contains(contains), "{text}");
        assert!(!text.contains("secret-"), "{text}");
        request.respond(json!({"message_id":888}));
    }
}

fn update(id: i64, text: &str) -> Value {
    json!({"update_id":id,"message":{
        "date":UNIX_EPOCH.elapsed().unwrap().as_secs(),
        "message_id":id,"chat":{"id":-1001234567890_i64, "type":"supergroup"},
        "from":{"id":456,"is_bot":false},"text":text
    }})
}

#[test]
fn shared_chat_only_the_addressed_host_acts_and_restart_retries_the_receipt() {
    let east = World::new();
    let west = World::new();
    let mut a = Host::start(&east, "EastBot");
    let mut b = Host::start(&west, "WestBot");
    a.sent(None, "@EastBot app");
    b.sent(None, "@WestBot app");
    let mut updates = json!([
        update(1, "/add@EastBot app Wrong person"),
        update(2, "/add@EastBot app Wrong group"),
        update(3, "/add@EastBot app Anonymous"),
        update(4, "/add@EastBot app Forwarded"),
        update(5, "/add app No address"),
        update(6, "/add@EastBot app Other bot"),
        update(7, "/add@EastBot app Improve search")
    ]);
    updates[0]["message"]["from"]["id"] = json!(999);
    updates[1]["message"]["chat"]["id"] = json!(-999);
    updates[2]["message"]["sender_chat"] = json!({"id":123});
    updates[3]["message"]["forward_origin"] = json!({});
    updates[5]["message"]["from"]["is_bot"] = json!(true);
    a.poll(0, updates.clone());
    b.poll(0, updates.clone());
    let receipt = a.request("sendMessage");
    assert!(receipt.args["text"].as_str().unwrap().contains("Queued #1"));
    // Crash after committing the change but before receiving a Telegram acknowledgement.
    drop(a);
    drop(receipt);
    let mut a = Host::start(&east, "EastBot");
    a.sent(Some(7), "Queued #1");
    a.sent(None, "Improve search");
    a.poll(8, updates);
    a.poll(
        8,
        json!([
            update(8, "/demote@EastBot app 1"),
            update(9, "/promote@EastBot app #1")
        ]),
    );
    a.sent(Some(8), "Returned #1");
    a.sent(Some(9), "Queued #1");
    b.poll(8, json!([update(8, "/projects@WestBot")]));
    b.sent(Some(8), "@WestBot · app");
    assert_eq!(east.ok(&["add", "Next"]).trim(), "#2");
    assert_eq!(west.ok(&["add", "First"]).trim(), "#1");
}

#[test]
fn the_operator_sees_a_blocker_and_answers_without_changing_the_queue() {
    let world = World::reviewed();
    world.fake("design.1.json", r#"{"owner_question":"Which library?"}"#);
    world.ok(&[
        "add",
        "Improve search",
        "--goal",
        "Find missing books",
        "--complexity",
        "L",
    ]);
    world.ok(&["run"]);
    let mut host = Host::start(&world, "BuildBot");
    host.sent(None, "Which library?");
    world.fake(
        "telegram.1.json",
        r#"{"sentence":"Please name the library. /retry@BuildBot app 1"}"#,
    );
    host.poll(
        0,
        json!([update(10, "/ask@BuildBot app Why is #1 waiting?")]),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let request = host.next();
        if request.method == "sendMessage" {
            assert_eq!(request.args["reply_parameters"]["message_id"], 10);
            assert!(
                request.args["text"]
                    .as_str()
                    .unwrap()
                    .contains("Please name the library"),
                "{}",
                request.args
            );
            request.respond(json!({}));
            break;
        }
        assert!(Instant::now() < deadline);
        request.respond(json!([]));
    }
    let prompt = world.prompt("telegram.1");
    for detail in ["Why is #1 waiting?", "Find missing books", "Which library?"] {
        assert!(prompt.contains(detail), "{prompt}");
    }
    assert!(!prompt.contains("secret-"));
    assert!(world.ok(&["status"]).contains("blocked"));
    host.poll(11, json!([update(11, "/retry@BuildBot app 1")]));
    host.sent(Some(11), "Queued #1 again");
    host.sent(None, "#1 ready");
    world.ok(&["cancel", "1", "Superseded"]);
    host.poll(12, json!([]));
    host.sent(None, "Superseded");
    host.poll(
        12,
        json!([update(
            12,
            "/say@BuildBot app project Prioritize offline use"
        )]),
    );
    host.sent(Some(12), "Wrote to the Lead about the project");
    world.until(&["discussion"], "Understood.");
    assert!(world.prompt("reply.1").contains("Prioritize offline use"));
    let poll = host.request("getUpdates");
    let mut shutdown = world
        .command(env!("CARGO_BIN_EXE_ktask-mk4"), "toy")
        .arg("shutdown")
        .spawn()
        .unwrap();
    world.until_exists(&format!("../mk4/processes/{}.end", host.child.id()));
    poll.respond(json!([]));
    assert!(shutdown.wait().unwrap().success());
    assert!(host.child.wait().unwrap().success());
}
