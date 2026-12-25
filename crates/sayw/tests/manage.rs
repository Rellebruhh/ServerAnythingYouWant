//! Manages one device from another one with the `sayw` program. Needs a systemd user session.

#![allow(clippy::unwrap_used, reason = "a failed unwrap is a failed test")]

mod common;

use std::{
    fs,
    io::Write,
    net::{Ipv4Addr, TcpListener},
    os::unix::{fs::symlink, net::UnixStream},
    path::{Path, PathBuf},
    process::Command,
    sync::mpsc::channel,
    thread,
};

use common::{
    Device, Image, PAGE, Running, address, get, no_other_servers, process_of, reply, wait_until,
};
use sayw_net::message;
use serde_json::{Value, json};

fn pair(shows_code: &Device, uses_code: &Device) {
    common::pair(
        |args| shows_code.command(args),
        |args| uses_code.command(args),
    );
}

/// A laptop, and a board that it may manage.
fn laptop_and_board() -> (Device, Device) {
    let (laptop, board) = (Device::new("laptop"), Device::new("board"));
    pair(&laptop, &board);
    board.sayw(&["grant", "laptop"]).unwrap();
    laptop.devices_until(|text| text.contains("is connected"));
    (laptop, board)
}

/// Sends the laptop's website to the board and runs it there. Returns what the laptop says.
fn run_site(laptop: &Device, board: &Device, text: &str) -> String {
    let folder = laptop.site(text);
    let _turn = no_other_servers();
    let options = ["run", &board.server, &folder, "--ram", "128MB"];
    laptop.sayw_on("board", &options).unwrap()
}

const NOTHING: [PathBuf; 0] = [];

/// The websites that were sent to a device, such as `my-site/1`.
fn uploads(device: &Device) -> Vec<PathBuf> {
    let folder = device.state.path().join("sayw/websites");
    let inside = |folder: &Path| -> Vec<PathBuf> {
        let entries = fs::read_dir(folder).into_iter().flatten().flatten();
        entries.map(|entry| entry.path()).collect()
    };
    let versions = inside(&folder).into_iter().flat_map(|site| inside(&site));
    versions.collect()
}

#[test]
fn a_device_manages_another_one_only_if_its_user_allows_it() {
    let (laptop, board) = (Device::new("laptop"), Device::new("board"));
    pair(&laptop, &board);
    laptop.devices_until(|text| text.contains("is connected"));
    let folder = laptop.site("from the laptop");
    let run = ["run", &board.server, &folder, "--ram", "128MB"];
    let error = laptop.sayw_on("board", &run).unwrap_err();
    assert!(error.contains("on board: sayw grant laptop"), "{error}");
    assert!(!board.orders().is_running().unwrap(), "nobody needs it");
    assert_eq!(uploads(&board), NOTHING);
    let error = board.sayw(&["grant", "tablet"]).unwrap_err();
    assert!(error.contains("no paired device called tablet"), "{error}");

    let text = board.sayw(&["grant", "laptop"]).unwrap();
    assert!(text.contains("sayw revoke laptop"), "{text}");
    let turn = no_other_servers();
    let text = laptop.sayw_on("board", &run).unwrap();
    drop(turn);
    let address = address(&text);
    let expected = format!("board--{}.localhost:", board.server);
    assert!(address.starts_with(&expected), "{text}");
    assert!(get(address).unwrap().ends_with("from the laptop"));
    let text = laptop.sayw(&["devices"]).unwrap();
    assert!(text.contains("--on board"), "{text}");
    let text = board.sayw(&["devices"]).unwrap();
    assert!(text.contains("sayw revoke laptop"), "{text}");
    // It doesn't work in the other direction.
    let error = board.sayw_on("laptop", &["list"]).unwrap_err();
    assert!(error.contains("on laptop: sayw grant board"), "{error}");

    // Left there because the board was turned off, for example.
    let cut_off = board.state.path().join("sayw/websites/cut-off/1");
    fs::create_dir_all(&cut_off).unwrap();
    board.sayw(&["revoke", "laptop"]).unwrap();
    assert!(!board.orders().is_running().unwrap());
    assert!(!cut_off.exists(), "nobody would tidy up later");
    assert_eq!(uploads(&board).len(), 1, "a server needs this one");
    let error = laptop.sayw_on("board", &["stop", &board.server]);
    let error = error.unwrap_err();
    assert!(error.contains("on board: sayw grant laptop"), "{error}");
    // It is still paired, and the server still runs.
    assert!(get(address).unwrap().ends_with("from the laptop"));
    let text = board.sayw(&["devices"]).unwrap();
    assert!(!text.contains("sayw revoke"), "{text}");
}

#[test]
fn servers_on_another_device_are_used_like_the_ones_here() {
    let (laptop, board) = laptop_and_board();
    let name = board.server.as_str();
    let on_board = |options: &[&str]| laptop.sayw_on("board", options);
    let text = on_board(&["list"]).unwrap();
    assert!(text.contains("no servers"), "{text}");
    let text = on_board(&["scan"]).unwrap();
    assert!(text.contains("Most RAM you can give"), "{text}");
    let text = on_board(&["scan", "--json"]).unwrap();
    assert!(text.contains("\"can_host\": true"), "{text}");

    let folder = laptop.site("hello");
    let error = on_board(&["run", name, &folder]).unwrap_err();
    assert!(error.contains("--ram 128MB"), "{error}");
    let mut too_much = laptop.command(&["run", name, &folder, "--ram", "9000GB"]);
    let output = too_much.args(["--on", "board"]).output().unwrap();
    let uploading = String::from_utf8(output.stdout).unwrap();
    assert_eq!(uploading, "", "it takes time, and is for nothing");
    let error = String::from_utf8(output.stderr).unwrap();
    assert!(
        error.contains("board says: 9000.0 GB of RAM is too much"),
        "{error}"
    );
    let text = run_site(&laptop, &board, "hello");
    let address = address(&text).to_owned();
    assert!(text.contains("running on board"), "{text}");
    let text = on_board(&["list"]).unwrap();
    let row = text.lines().find(|line| line.starts_with(name)).unwrap();
    assert!(
        row.contains("running") && row.contains("of 128 MB"),
        "{row}"
    );
    assert!(row.contains(&address), "{row}");
    // The board itself opens it at an address of its own.
    let text = board.sayw(&["list"]).unwrap();
    assert!(
        !text.contains(&address) && text.contains("http://"),
        "{text}"
    );
    let error = on_board(&["run", name, &folder, "--ram", "128MB"]).unwrap_err();
    assert!(error.contains("already a server called"), "{error}");
    let hint = format!("sayw remove {name} --on board");
    assert!(error.contains(&hint), "{error}");
    let error = on_board(&["start", name]).unwrap_err();
    assert!(error.contains("already running"), "{error}");
    let error = on_board(&["stop", "nobody"]).unwrap_err();
    assert!(error.contains("no server called nobody"), "{error}");

    let _turn = no_other_servers();
    let text = on_board(&["stop", name]).unwrap();
    let hint = format!("sayw start {name} --on board");
    assert!(text.contains(&hint), "{text}");
    assert!(get(&address).unwrap().contains("isn't running on board"));
    let text = on_board(&["list"]).unwrap();
    assert!(text.contains("stopped"), "{text}");
    let text = on_board(&["start", name, "--ram", "192MB"]).unwrap();
    assert!(
        text.contains("up to 192 MB") && text.contains(&address),
        "{text}"
    );
    assert!(get(&address).unwrap().ends_with("hello"));
}

#[test]
fn a_website_is_replaced_as_a_whole() {
    let (laptop, board) = laptop_and_board();
    let name = board.server.as_str();
    let on_board = |options: &[&str]| laptop.sayw_on("board", options);
    let text = run_site(&laptop, &board, "first");
    let address = address(&text).to_owned();
    let page = || get(&address).unwrap();
    let folder = laptop.site("second");
    fs::write(Path::new(&folder).join("new.html"), "new").unwrap();

    let _turn = no_other_servers();
    let text = on_board(&["update", name, &folder]).unwrap();
    assert!(text.contains(&address), "{text}");
    assert!(page().ends_with("second"));
    let [version] = &uploads(&board)[..] else {
        unreachable!("the first version is still there");
    };
    assert!(
        version.ends_with(format!("{name}/2")),
        "{}",
        version.display()
    );
    assert_eq!(fs::read(version.join("new.html")).unwrap(), b"new");

    let empty = tempfile::tempdir().unwrap();
    let error = on_board(&["update", name, empty.path().to_str().unwrap()]).unwrap_err();
    assert!(error.contains("no index.html"), "{error}");
    for nobody in [&["update", "nobody", &folder][..], &["update", "nobody"]] {
        let error = on_board(nobody).unwrap_err();
        assert!(error.contains("no server called nobody"), "{error}");
    }
    let error = on_board(&["update", name]).unwrap_err();
    let hint =
        format!("isn't an app. To replace its files, run: sayw update {name} FOLDER --on board");
    assert!(error.contains(&hint), "{error}");
    assert_eq!(uploads(&board), std::slice::from_ref(version));

    on_board(&["stop", name]).unwrap();
    let text = on_board(&["update", name, &laptop.site("third")]).unwrap();
    assert!(
        text.contains(&format!("sayw start {name} --on board")),
        "{text}"
    );
    assert!(page().contains("isn't running on board"));
    on_board(&["start", name]).unwrap();
    assert!(page().ends_with("third"));
    assert_eq!(uploads(&board).len(), 1);
}

#[test]
fn an_update_that_does_not_work_changes_nothing() {
    let (laptop, board) = laptop_and_board();
    let name = board.server.as_str();
    run_site(&laptop, &board, "first");
    let list = || laptop.sayw_on("board", &["list"]).unwrap();
    let address = address(&board.sayw(&["list"]).unwrap()).to_owned();
    let port = address.rsplit_once(':').unwrap().1.parse().unwrap();
    let folder = laptop.site("second");

    let _turn = no_other_servers();
    let (done, is_done) = channel::<()>();
    let error = thread::scope(|scope| {
        // Another program takes the port as soon as the website stops.
        scope.spawn(move || {
            let taken = || TcpListener::bind((Ipv4Addr::LOCALHOST, port)).ok();
            let _port = std::iter::repeat_with(taken).find(Option::is_some);
            is_done.recv().ok();
        });
        let result = laptop.sayw_on("board", &["update", name, &folder]);
        drop(done);
        result.unwrap_err()
    });
    let expected = format!("board says: couldn't start {name}: ");
    assert!(error.contains(&expected), "{error}");
    let text = list();
    assert!(text.contains("didn't start"), "{error}{text}");
    let [version] = &uploads(&board)[..] else {
        unreachable!("the new version is still there");
    };
    assert!(version.ends_with(format!("{name}/1")));
    laptop.sayw_on("board", &["start", name]).unwrap();
    assert!(get(&address).unwrap().ends_with("first"));
}

#[test]
fn what_visitors_never_see_is_not_sent() {
    let (laptop, board) = laptop_and_board();
    let folder = PathBuf::from(laptop.site("hello"));
    fs::create_dir(folder.join("css")).unwrap();
    for file in [".env", "css/server.key", "css/style.css"] {
        fs::write(folder.join(file), file).unwrap();
    }
    symlink("/etc/passwd", folder.join("link.txt")).unwrap();
    let text = run_site(&laptop, &board, "hello");
    assert!(text.contains(".env, css/server.key, link.txt"), "{text}");
    assert!(text.contains("2 files"), "{text}");
    let [version] = &uploads(&board)[..] else {
        unreachable!("there is one website");
    };
    for file in [".env", "css/server.key", "link.txt"] {
        assert!(!version.join(file).exists(), "{file}");
    }
    assert!(version.join("css/style.css").exists());
}

/// The files may exist nowhere else any more.
#[test]
fn the_files_of_a_website_are_deleted_only_after_a_question() {
    let (laptop, board) = laptop_and_board();
    let name = board.server.as_str();
    run_site(&laptop, &board, "hello");
    let remove = ["remove", name, "--on", "board"];
    for typed in ["", "yes"] {
        let mut asking = Running::new(&mut laptop.command(&remove));
        asking.after("deletes");
        asking.type_line(typed);
        let error = asking.finish().unwrap_err();
        assert!(error.contains("cancelled"), "{error}");
    }
    // The same on the board itself.
    let error = board.sayw(&["remove", name]).unwrap_err();
    assert!(error.contains("cancelled"), "{error}");
    assert_eq!(uploads(&board).len(), 1);
    assert!(board.sayw(&["list"]).unwrap().contains("running"));

    let mut asking = Running::new(&mut laptop.command(&remove));
    asking.after("deletes");
    asking.type_line(name);
    let text = asking.finish().unwrap();
    assert!(text.contains(&format!("{name} is removed")), "{text}");
    assert_eq!(uploads(&board), NOTHING);
    assert!(board.sayw(&["list"]).unwrap().contains("no servers"));

    // A website in a folder of the board's user stays, so there is nothing to ask.
    board.run_site("on the board");
    let text = laptop.sayw(&remove).unwrap();
    assert!(text.contains("still"), "{text}");
    assert!(board.state.path().join("site/index.html").exists());
}

/// Nobody can take it back once strangers have seen it.
#[test]
fn a_server_becomes_public_only_after_a_question() {
    let (laptop, board) = laptop_and_board();
    let name = board.server.as_str();
    run_site(&laptop, &board, "for me only");
    for typed in ["", "yes", "board"] {
        let mut asking = Running::new(&mut laptop.command(&["publish", name, "--on", "board"]));
        asking.after("on board public. Anyone on the internet");
        asking.type_line(typed);
        let error = asking.finish().unwrap_err();
        assert!(
            error.contains(&format!("{name} is still private")),
            "{error}"
        );
    }
    // The board insists on it, too.
    let publish = json!({"Publish": {"name": name, "is_confirmed": false}});
    let reply = reply(&mut laptop.order("board", &publish));
    assert_eq!(reply, json!({"IsPrivate": "Upload"}));

    let text = laptop.sayw_on("board", &["unpublish", name]).unwrap();
    assert!(text.contains("private already"), "{text}");
    let _turn = no_other_servers();
    laptop.sayw_on("board", &["stop", name]).unwrap();
    let error = laptop.sayw_on("board", &["publish", name]).unwrap_err();
    let hint = format!("sayw start {name} --on board");
    assert!(error.contains(&hint), "{error}");
}

#[test]
fn an_upload_that_breaks_off_leaves_nothing() {
    let (laptop, board) = laptop_and_board();
    let folder = laptop.site("hello");
    // Takes no space here, and is large enough to be interrupted.
    let film = fs::File::create(Path::new(&folder).join("film.mp4")).unwrap();
    film.set_len(1 << 30).unwrap();
    let run = ["run", &board.server, &folder, "--ram", "128MB"];
    let run = [&run[..], &["--on", "board"]].concat();
    let mut upload = laptop.command(&run).spawn().unwrap();
    wait_until("it has begun", || !uploads(&board).is_empty());
    upload.kill().unwrap();
    upload.wait().unwrap();
    wait_until("nothing is left", || uploads(&board).is_empty());
    let text = board.sayw(&["list"]).unwrap();
    assert!(text.contains("no servers"), "{text}");

    // The same if the board is turned off, and on again.
    let mut upload = laptop.command(&run).spawn().unwrap();
    wait_until("it has begun once more", || !uploads(&board).is_empty());
    kill(&board.orders().unit());
    assert!(!upload.wait().unwrap().success());
    wait_until("nothing is left", || uploads(&board).is_empty());

    // The same if the right to do it is taken back in the meantime.
    let mut upload = laptop.command(&run).spawn().unwrap();
    wait_until("it has begun again", || !uploads(&board).is_empty());
    board.sayw(&["revoke", "laptop"]).unwrap();
    assert!(!upload.wait().unwrap().success());
    assert_eq!(uploads(&board), NOTHING);
}

fn kill(service: &str) {
    let process = process_of(service);
    let mut kill = Command::new("kill");
    let killed = kill.args(["-KILL", process.trim()]).status();
    assert!(killed.unwrap().success());
}

#[test]
fn orders_still_arrive_after_a_crash_or_an_upgrade() {
    let (laptop, board) = (Device::new("laptop"), Device::with_own_program("board"));
    pair(&laptop, &board);
    board.sayw(&["grant", "laptop"]).unwrap();
    let is_managed = || laptop.sayw_on("board", &["list"]).is_ok();
    wait_until("it works", is_managed);
    for service in [board.service().unit(), board.orders().unit()] {
        kill(&service);
        wait_until("it works again", is_managed);
    }

    let orders = board.orders().unit();
    let before = process_of(&orders);
    board.sayw(&["devices"]).unwrap();
    assert_eq!(process_of(&orders), before, "nothing has changed");
    board.replace_program();
    board.sayw(&["devices"]).unwrap();
    assert_ne!(process_of(&orders), before);
    wait_until("it works with the new one", is_managed);

    // Both are back after the user has logged in again.
    board.log_out();
    assert!(!is_managed());
    board.sayw(&["internal-resume"]).unwrap();
    wait_until("it works after logging in", is_managed);
    // Nothing keeps running for no one.
    board.sayw(&["unpair", "laptop"]).unwrap();
    assert!(!board.orders().is_running().unwrap());
}

/// Why it hasn't done something.
fn problem(device: &mut UnixStream) -> String {
    let reply = reply(device);
    let text = reply.pointer("/Problem/text").and_then(Value::as_str);
    text.unwrap_or_default().to_owned()
}

#[test]
fn a_device_can_not_do_more_than_it_is_meant_to() {
    let (laptop, board) = laptop_and_board();
    let name = board.server.as_str();
    let ram = 128 << 20;
    let app_with = |image: &str, port: u16, folder: &str, options: Value| {
        let app = json!({"image": image, "port": port, "keeps": [folder], "options": options});
        json!({"RunApp": {"name": name, "ram_bytes": ram, "app": app}})
    };
    let app = |image: &str, port, folder: &str| app_with(image, port, folder, json!({}));
    let told = |options| app_with("localhost/x", 80, "/data", options);
    let right = app("localhost/x", 80, "/data");
    let answer = problem(&mut laptop.order("board", &right));
    assert!(!answer.contains("newer version"), "{answer}");
    for odd in [
        json!("Reboot"),
        json!({"Grant": {"name": "tablet"}}),
        json!({"RunSite": {"name": name, "ram_bytes": ram, "folder": "/etc"}}),
        app("--privileged", 80, "/data"),
        app("localhost/x", 0, "/data"),
        app("localhost/x", 80, "/data:/etc"),
        told(json!({"user": "--privileged"})),
        told(json!({"temp": ["/proc"]})),
        told(json!({"settings": ["A=1\nB=2"]})),
        told(json!({"volumes": ["/etc:/etc"]})),
        json!({"Stop": {"name": "../link/devices/laptop"}}),
        json!([]),
    ] {
        let problem = problem(&mut laptop.order("board", &odd));
        assert!(problem.contains("newer version"), "{odd}: {problem}");
    }

    let site = |files: u32, bytes: u64| {
        let size = json!({"files": files, "bytes": bytes});
        json!({"RunSite": {"name": name, "ram_bytes": ram, "size": size}})
    };
    for (files, bytes, expected) in [(1, u64::MAX, "of storage"), (u32::MAX, 1, "50000 files")] {
        let problem = problem(&mut laptop.order("board", &site(files, bytes)));
        assert!(problem.contains(expected), "{problem}");
    }
    for (path, contents, expected) in [
        ("../index.html", "x", "newer version"),
        ("/etc/index.html", "x", "newer version"),
        ("blog/../../index.html", "x", "newer version"),
        (".env", "x", "newer version"),
        ("server.key", "x", "newer version"),
        ("index.html", "more than agreed", "changed on the way"),
        ("page.html", "x", "no index.html"),
    ] {
        let mut board = laptop.order("board", &site(1, 1));
        assert_eq!(reply(&mut board), "SendFiles");
        let header = json!({"path": path, "bytes": contents.len()});
        message::write(&mut board, &header).unwrap();
        board.write_all(contents.as_bytes()).unwrap();
        let problem = problem(&mut board);
        assert!(problem.contains(expected), "{path}: {problem}");
    }
    wait_until("nothing is left", || uploads(&board).is_empty());
    let text = board.sayw(&["list"]).unwrap();
    assert!(text.contains("no servers"), "{text}");

    // It can only delete files that were sent.
    board.run_site("on the board");
    let remove = json!({"Remove": {"name": name, "may_delete": true}});
    let reply = reply(&mut laptop.order("board", &remove));
    let left = &reply["Done"]["Removed"]["left"];
    assert!(left["Folder"].is_string(), "{reply}");
    assert!(board.state.path().join("site/index.html").exists());
}

#[test]
fn a_device_that_was_broken_into_can_not_fool_the_one_that_manages_it() {
    let (laptop, board) = laptop_and_board();
    board.orders().stop().unwrap();
    // Takes the next order in place of the board's own program, and says something else.
    let say = |replies: &[Value]| {
        let mut laptop = UnixStream::connect(board.service().control().unwrap()).unwrap();
        message::write(&mut laptop, &json!("TakeOrders")).unwrap();
        reply(&mut laptop);
        for reply in replies {
            message::write(&mut laptop, reply).unwrap();
        }
    };
    let ask = |args: &[&str], replies: &[Value]| {
        thread::scope(|scope| {
            scope.spawn(|| say(replies));
            laptop.sayw_on("board", args)
        })
    };
    let no = json!({"Problem": {"text": "\u{1b}[2J\u{7}no", "hint": null}});
    let error = ask(&["list"], &[no]).unwrap_err();
    assert!(error.ends_with("board says: [2Jno\n"), "{error:?}");
    let yes = json!({"Done": {"Text": "\u{1b}]0;title\u{7}yes"}});
    assert_eq!(ask(&["scan"], &[yes]).unwrap(), "]0;titleyes\n");
    for (args, odd) in [
        (&["list"][..], json!("Dance")),
        (&["list"], json!("SendFiles")),
        (&["scan"], json!({"Done": "Ok"})),
        (&["stop", "my-site"], json!({"HoldsFiles": "saved"})),
        (&["publish", "my-site"], json!({"HoldsFiles": "saved"})),
        (
            &["publish", "my-site"],
            json!({"Task": {"SignIn": "https://login.tailscale.com.evil.example/a/1"}}),
        ),
        (&["publish", "my-site"], json!({"IsPublic": "evil.example"})),
    ] {
        let error = ask(args, &[odd]).unwrap_err();
        assert!(error.contains("doesn't understand"), "{error}");
    }
    let error = ask(&["list"], &[]).unwrap_err();
    assert!(error.contains("ended too early"), "{error}");
}

#[test]
fn a_device_that_is_away_can_not_be_managed() {
    let (laptop, board) = laptop_and_board();
    let error = laptop.sayw_on("tablet", &["list"]).unwrap_err();
    assert!(error.contains("no paired device called tablet"), "{error}");
    board.log_out();
    laptop.devices_until(|text| text.contains("isn't connected"));
    let error = laptop.sayw_on("board", &["list"]).unwrap_err();
    assert!(error.contains("board isn't connected"), "{error}");
}

/// Otherwise the user would hear only that the device doesn't answer.
#[test]
fn damaged_settings_are_reported_to_the_other_device() {
    let (laptop, board) = laptop_and_board();
    let damaged = board.state.path().join("sayw/servers/old.json");
    fs::write(&damaged, "{").unwrap();
    kill(&board.orders().unit());
    wait_until("the other device knows what is wrong", || {
        let error = laptop.sayw_on("board", &["list"]).unwrap_err();
        error.contains("board says") && error.contains("old.json are damaged")
    });
    fs::remove_file(damaged).unwrap();
}

#[test]
fn the_right_can_be_taken_back_even_if_nothing_else_works() {
    let (laptop, board) = laptop_and_board();
    let servers = board.state.path().join("sayw/servers");
    fs::remove_dir(&servers).unwrap();
    fs::write(&servers, "").unwrap();
    let orders = board.orders().unit();
    let state = || common::systemctl(&["show", "--property=ActiveState", "--value", &orders]);
    kill(&orders);
    wait_until("it gives up", || state().trim() == "failed");
    let error = laptop.sayw_on("board", &["list"]).unwrap_err();
    assert!(error.contains("doesn't answer"), "{error}");

    board.sayw(&["revoke", "laptop"]).unwrap();
    assert_eq!(state().trim(), "inactive", "nothing is left of it");
    let error = laptop.sayw_on("board", &["list"]).unwrap_err();
    assert!(error.contains("on board: sayw grant laptop"), "{error}");
}

#[test]
fn the_program_that_takes_orders_has_a_limit() {
    let (_laptop, board) = laptop_and_board();
    let group = common::systemctl(&[
        "show",
        "--property=ControlGroup",
        "--value",
        &board.orders().unit(),
    ]);
    let group = Path::new("/sys/fs/cgroup").join(group.trim().trim_start_matches('/'));
    let read = |file: &str| fs::read_to_string(group.join(file)).unwrap();
    assert_eq!(read("memory.max").trim(), "536870912");
    assert_eq!(read("memory.swap.max").trim(), "0");
}

#[test]
#[ignore = "needs Podman"]
fn an_app_can_be_run_on_another_device() {
    let (laptop, board) = laptop_and_board();
    let name = board.server.as_str();
    let on_board = |options: &[&str]| laptop.sayw_on("board", options);
    let missing = ["run", name, "--app", "localhost/nope", "--ram", "128MB"];
    let error = on_board(&missing).unwrap_err();
    assert!(error.contains("board says: there is no image"), "{error}");

    let app = PAGE.replace("/www", "/data");
    let app = format!("echo \"$TITLE\" > /data/index.html\n{app}");
    let image = Image::with_settings(name, &app, &["VOLUME /data"]);
    let _turn = no_other_servers();
    let run = ["run", name, "--app", &image.name, "--ram", "128MB"];
    let options = ["--keep", "/more", "--set", "TITLE=My app"];
    let text = on_board(&[&run[..], &options].concat()).unwrap();
    let says = format!("Starting {name} on board. This can take a few minutes.\n");
    assert!(text.contains(&says), "{text}");
    assert!(text.contains("keeps its files in /data, /more."), "{text}");
    assert!(get(address(&text)).unwrap().ends_with("My app\n"));
    let error = on_board(&["update", name, &laptop.site("no app")]).unwrap_err();
    assert!(error.contains("isn't a website"), "{error}");
    assert_eq!(uploads(&board), NOTHING);
    let text = on_board(&["update", name]).unwrap();
    assert!(text.contains("is up to date on board"), "{text}");
    let changes = ["--keep", "/extra", "--set", "TITLE=New"];
    let text = on_board(&[&["update", name], &changes[..]].concat()).unwrap();
    let says = format!("Updating {name} on board. This can take a few minutes.\n");
    assert!(text.contains(&says), "{text}");
    assert!(text.contains(&format!("{name} is updated")), "{text}");
    assert!(text.contains("in /data, /more, /extra."), "{text}");
    assert!(get(address(&text)).unwrap().ends_with("New\n"));

    let mut asking = Running::new(&mut laptop.command(&["remove", name, "--on", "board"]));
    let about = asking.after("This permanently deletes all files that ");
    assert!(about.ends_with("has saved on board."), "{about}");
    asking.type_line(name);
    let text = asking.finish().unwrap();
    assert!(text.contains("Its files on board are deleted"), "{text}");
    assert!(text.contains(&image.name), "{text}");
}
