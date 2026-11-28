// Tests for the Add a machine section's download guess and command lines (app/machine-downloads.ts).
import assert from "node:assert/strict";
import { test } from "vitest";
import { downloadPath, guessTarget, joinLines } from "../app/machine-downloads.ts";

const ALL = ["linux-x86_64", "windows-x86_64", "macos-aarch64"];
const ORIGIN = "https://director.example.com";
const CODE = "ab".repeat(32);

const tests = {
  "the guess follows the browser's OS, among the builds offered"() {
    const agents = {
      windows:
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Safari/537.36",
      linux: "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0",
      armLinux: "Mozilla/5.0 (X11; Linux aarch64; rv:140.0) Gecko/20100101 Firefox/140.0",
      android:
        "Mozilla/5.0 (Linux; Android 15; Pixel 9) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0 Mobile Safari/537.36",
      mac: "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.0 Safari/605.1.15",
      iphone:
        "Mozilla/5.0 (iPhone; CPU iPhone OS 19_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/19.0 Mobile/15E148 Safari/604.1",
    };
    assert.equal(guessTarget(agents.windows, ALL), "windows-x86_64");
    assert.equal(guessTarget(agents.linux, ALL), "linux-x86_64");
    // Its browser says Intel, but Macs are Apple silicon now.
    assert.equal(guessTarget(agents.mac, ALL), "macos-aarch64");
    for (const name of ["armLinux", "android", "iphone"]) {
      assert.equal(guessTarget(agents[name], ALL), null, name);
    }
    // A build the server doesn't offer is never the guess.
    assert.equal(guessTarget(agents.windows, ["linux-x86_64"]), null);
    assert.equal(guessTarget(agents.mac, ["linux-x86_64", "windows-x86_64"]), null);
    assert.equal(guessTarget(agents.linux, []), null);
  },

  "with no build, the join alone, for a program already installed"() {
    assert.equal(joinLines(null, ORIGIN, CODE), `director-machine join ${ORIGIN} ${CODE}`);
  },

  "Windows: curl.exe downloads with the code, then the join runs the download"() {
    const [download, join, ...rest] = joinLines("windows-x86_64", ORIGIN, CODE).split("\n");
    assert.deepEqual(rest, []);
    assert.equal(
      download,
      `curl.exe -fLo director-machine.exe -H "Authorization: Bearer ${CODE}" ${ORIGIN}/api/machines/download/windows-x86_64`,
    );
    assert.equal(join, `.\\director-machine.exe join ${ORIGIN} ${CODE}`);
  },

  "Linux: curl downloads with the code and makes it runnable, then the join runs it"() {
    const [download, join, ...rest] = joinLines("linux-x86_64", ORIGIN, CODE).split("\n");
    assert.deepEqual(rest, []);
    assert.equal(
      download,
      `curl -fLo director-machine -H "Authorization: Bearer ${CODE}" ${ORIGIN}/api/machines/download/linux-x86_64 && chmod +x director-machine`,
    );
    assert.equal(join, `./director-machine join ${ORIGIN} ${CODE}`);
  },

  "macOS: the same lines as Linux, with the Mac build"() {
    const [download, join, ...rest] = joinLines("macos-aarch64", ORIGIN, CODE).split("\n");
    assert.deepEqual(rest, []);
    assert.equal(
      download,
      `curl -fLo director-machine -H "Authorization: Bearer ${CODE}" ${ORIGIN}/api/machines/download/macos-aarch64 && chmod +x director-machine`,
    );
    assert.equal(join, `./director-machine join ${ORIGIN} ${CODE}`);
  },

  "the browser link is the same route, from the page's own origin"() {
    assert.equal(downloadPath("linux-x86_64"), "/api/machines/download/linux-x86_64");
  },
};

for (const [name, run] of Object.entries(tests)) test(name, run);
