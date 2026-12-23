// Run with: node --test ui/words.test.js
import assert from "node:assert/strict";
import { test } from "node:test";

import {
  MIB, atMost, deviceStatus, headline, partsOfRam, placeName, shortPath, speedOf, statusOf,
  stayingOn, suggestName, ticks, whoCanOpen,
} from "./words.js";

const GIB = 1024 * MIB;

test("amounts read like those in the terminal", () => {
  for (const [bytes, text] of [
    [128 * MIB, "128 MB"],
    [1023 * MIB, "1023 MB"],
    [GIB, "1.0 GB"],
    [1408 * MIB, "1.3 GB"],
    [16 * GIB, "16.0 GB"],
  ]) {
    assert.equal(atMost(bytes), text);
  }
});

test("names come from the folder or image and are always allowed", () => {
  for (const [from, name] of [
    ["/home/me/my-site", "my-site"],
    ["/home/me/My Holiday Photos (2026)/", "my-holiday-photos-2026"],
    ["~/Café", "cafe"],
    ["/srv/--a--b--", "a-b"],
    ["/srv/日本", "my-server"],
    ["", "my-server"],
    ["ghcr.io/me/App_One:v1.2", "app-one"],
    ["ghcr.io/me/app@sha256:abc", "app"],
    [`/srv/${"x".repeat(31)}-yz`, "x".repeat(31)],
  ]) {
    const suggested = suggestName(from, []);
    assert.equal(suggested, name, from);
    assert.match(suggested, /^[a-z0-9]+(-[a-z0-9]+)*$/);
    assert.ok(suggested.length <= 32);
  }
  assert.equal(suggestName("/a/blog", ["blog", "blog-2"]), "blog-3");
  const long = suggestName("/" + "x".repeat(40), ["x".repeat(32)]);
  assert.equal(long, "x".repeat(30) + "-2");
});

const device = (total, available, most) => ({
  ram: { total_bytes: total * MIB, available_bytes: available * MIB },
  ram_budget: most && { max_bytes: most * MIB },
});
const running = (limit, used) => ({
  ram_bytes: limit * MIB, ram_used_bytes: used * MIB, address: "a.localhost:8300",
});

test("the parts of the rail always add up to all RAM", () => {
  const sum = (parts) =>
    parts.used + parts.free + parts.kept + parts.servers.reduce((a, b) => a + b, 0);

  // 1000 MB is available, of which the server may still claim 100 MB.
  const parts = partsOfRam(device(2048, 1000, 512), [running(128, 28)]);
  assert.deepEqual(parts, {
    used: 1020 * MIB,
    servers: [128 * MIB],
    free: 512 * MIB,
    kept: 388 * MIB,
  });
  assert.equal(sum(parts), 2048 * MIB);

  // A stopped server holds nothing, and there may be nothing to give.
  const stopped = { ...running(128, 0), address: null };
  const none = partsOfRam(device(2048, 300, null), [stopped]);
  assert.deepEqual(none.servers, [0]);
  assert.equal(none.free, 0);
  assert.equal(sum(none), 2048 * MIB);

  // Figures read a moment apart may not fit together.
  const odd = partsOfRam(device(1024, 1024, 512), [running(600, 0)]);
  assert.equal(sum(odd), 1024 * MIB);
  assert.ok(Object.values(odd).flat().every((bytes) => bytes >= 0));
});

test("the scale has few, round steps", () => {
  assert.deepEqual(ticks(2 * GIB), [0, 0.5, 1, 1.5, 2]);
  assert.deepEqual(ticks(7.4 * GIB), [0, 1, 2, 3, 4, 5, 6, 7]);
  assert.deepEqual(ticks(62 * GIB), [0, 8, 16, 24, 32, 40, 48, 56]);
  assert.deepEqual(ticks(0.45 * GIB), [0, 0.125, 0.25, 0.375]);
});

test("the headline says what you give and what the device keeps", () => {
  const seven = device(7168, 3000, 2048);
  assert.deepEqual(headline({ device: seven, servers: [], giving: { name: "", bytes: 128 * MIB } }), [
    "Give your server 128 MB.",
    "This device keeps 6.8 GB.",
  ]);
  const one = { ...running(256, 10), name: "blog", state: "running" };
  assert.deepEqual(
    headline({ device: seven, servers: [one], giving: { name: "shop", bytes: GIB } }),
    ["Give shop 1.0 GB.", "This device keeps 5.7 GB."],
  );
  assert.deepEqual(headline({ device: seven, servers: [one] }), [
    "blog is running.",
    "This device keeps 6.7 GB.",
  ]);
  const off = { ...one, name: "shop", state: "stopped", address: null };
  assert.equal(headline({ device: seven, servers: [one, off, one] })[0], "2 servers are running.");
  assert.equal(headline({ device: seven, servers: [off] })[0], "Nothing is running.");
  for (const state of ["starting", "downloading"]) {
    const soon = { ...one, name: "shop", state };
    assert.equal(headline({ device: seven, servers: [one, soon] })[0], "shop is starting.");
  }
});

test("every state is explained in words", () => {
  const server = (state, more) => ({
    ...running(128, 21), state, problem: null, what: { type: "site" }, ...more,
  });
  assert.equal(statusOf(server("running")), "Using 21 of 128 MB");
  assert.equal(statusOf(server("running", { ram_used_bytes: 1 })), "Using less than 1 of 128 MB");
  assert.equal(statusOf(server("stopped")), "Off. It can use up to 128 MB");
  assert.equal(statusOf(server("starting")), "Starting");
  assert.match(statusOf(server("downloading")), /^Downloading/);
  assert.match(statusOf(server("ran_out_of_ram")), /needed more than 128 MB/);
  assert.equal(statusOf(server("failed", { problem: "It broke." })), "It broke.");
  assert.equal(statusOf(server("failed")), "It stopped because of an error.");
  assert.equal(statusOf(server("running", { ram_bytes: 2 * GIB })), "Using 21 MB of 2.0 GB");
  // An action that failed is worth more than the usual figures.
  assert.equal(statusOf(server("stopped", { problem: "No." })), "No.");
});

test("paths in the home folder are shortened", () => {
  assert.equal(shortPath("/home/me/blog", "/home/me"), "~/blog");
  assert.equal(shortPath("/home/me", "/home/me"), "~");
  assert.equal(shortPath("/home/me2/blog", "/home/me"), "/home/me2/blog");
  assert.equal(placeName("/home/me/Documents/blog", "/home/me"), "Home / Documents / blog");
  assert.equal(placeName("/home/me", "/home/me"), "Home");
  assert.equal(placeName("/media/usb", "/home/me"), "/ media / usb");
});

test("a server says which devices can open it", () => {
  const named = (...names) => names.map((name) => ({ name }));
  assert.equal(whoCanOpen([]), "Only this device can open it.");
  assert.equal(whoCanOpen(named("phone")), "This device and phone can open it.");
  assert.equal(
    whoCanOpen(named("phone", "tablet")),
    "This device, phone and tablet can open it.",
  );
  assert.equal(
    whoCanOpen(named("a", "b", "c")),
    "This device and your 3 paired devices can open it.",
  );
});

test("the switch says what happens to servers without their user", () => {
  assert.equal(stayingOn(true), "They also start by themselves when this device starts.");
  assert.equal(stayingOn(false), "Now they stop when you log out, and start again when you log in.");
});

test("a paired device says how it is connected", () => {
  assert.equal(
    deviceStatus({ state: "connected", delay_ms: 2.345 }),
    "Connected, 2.3 ms away",
  );
  // It has only just connected.
  assert.equal(deviceStatus({ state: "connected", delay_ms: null }), "Connected");
  assert.match(deviceStatus({ state: "not_connected" }), /^Not connected\. Check that it is on/);
  assert.match(deviceStatus({ state: "forgotten" }), /no longer knows this device/);
});

test("a measured speed is one line that anyone can compare", () => {
  const speed = {
    bytes_per_second: 624_900_000, idle_ms: 0.61, idle_slow_ms: 1, busy_ms: 0.94, busy_slow_ms: 2,
  };
  assert.equal(
    speedOf(speed),
    "624 MB per second. Delay 0.6 ms, or 0.9 ms while busy.",
  );
  assert.match(speedOf({ ...speed, bytes_per_second: 3_456_000 }), /^3\.4 MB per second\./);
  assert.match(speedOf({ ...speed, bytes_per_second: 20_000 }), /^Less than 0\.1 MB per second\./);
});
