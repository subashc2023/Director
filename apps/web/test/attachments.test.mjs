// Tests for the message box's file checks (app/attachments.ts), which mirror the daemon's (files.rs).
import assert from "node:assert/strict";
import { test } from "node:test";
import { messageProblem, problemOf, readsProblem, scaledSize, sniff } from "../app/attachments.ts";

const bytes = (...values) => new Uint8Array(values);
const text = (words) => new TextEncoder().encode(words);

test("each kind is known by its bytes, and text is any UTF-8 with no NUL", () => {
  assert.equal(sniff(bytes(0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0)), "png");
  assert.equal(sniff(bytes(0xff, 0xd8, 0xff, 0xe0)), "jpeg");
  assert.equal(sniff(text("GIF87a..")), "gif");
  assert.equal(sniff(text("GIF89a..")), "gif");
  assert.equal(sniff(text("RIFF\x00\x00\x00\x00WEBPVP8 ")), "webp");
  assert.equal(sniff(text("%PDF-1.7")), "pdf");
  assert.equal(sniff(text("x,y\n1,2\n")), "text");
  assert.equal(sniff(text("Use <svg> for icons.")), "text", "an SVG named in a text's words");
});

test("anything else is refused: SVG, HEIC, a ZIP, a NUL, bytes that aren't UTF-8", () => {
  const svg = '<?xml version="1.0"?>\n<!-- a -->\n<!DOCTYPE svg>\n<SVG xmlns="x"/>';
  assert.equal(sniff(text(svg)), null);
  assert.equal(sniff(bytes(0, 0, 0, 0x18, 0x66, 0x74, 0x79, 0x70, 0x68, 0x65, 0x69, 0x63)), null);
  assert.equal(sniff(bytes(0x50, 0x4b, 0x03, 0x04, 0x14, 0)), null);
  assert.equal(sniff(text("a\x00b")), null);
  assert.equal(sniff(bytes(0x61, 0xff, 0x62)), null);
  assert.equal(sniff(text("GIF88a..")), "text", "not a GIF's version: plain text");
});

test("each kind's limit holds at its edge, as the daemon's does", () => {
  assert.equal(problemOf("png", 5_000_000), null);
  assert.equal(problemOf("webp", 5_000_001), "Over 5 MB");
  assert.equal(problemOf("pdf", 20_000_000), null);
  assert.equal(problemOf("pdf", 20_000_001), "Over 20 MB");
  assert.equal(problemOf("text", 256_000), null);
  assert.equal(problemOf("text", 256_001), "Over 256 KB");
  assert.equal(problemOf("text", 0), "Empty");
  assert.equal(problemOf(null, 10), "Images, PDFs and text only");
  assert.equal(problemOf(null, 30_000_000), "Over 20 MB", "too big to read, whatever it is");
});

test("a model known not to read a kind refuses it; one that may is sent", () => {
  const none = { images: false, pdfs: false };
  assert.equal(readsProblem("png", none), "Model can't read images");
  assert.equal(readsProblem("pdf", none), "Model can't read PDFs");
  assert.equal(readsProblem("text", none), null);
  assert.equal(readsProblem("gif", { images: null, pdfs: false }), null, "unknown: the daemon tries");
  assert.equal(readsProblem("pdf", { images: false, pdfs: true }), null);
  assert.equal(readsProblem("jpeg", null), null, "a model the list doesn't have");
});

test("a message holds 10 files and 25 MB of them", () => {
  assert.equal(messageProblem(Array(10).fill(1)), null);
  assert.equal(messageProblem(Array(11).fill(1)), "At most 10 files");
  assert.equal(messageProblem([20_000_000, 5_000_000]), null);
  assert.equal(messageProblem([20_000_000, 5_000_001]), "Over 25 MB together");
});

test("a PNG, JPEG or WebP past 2,000 px on its long edge is scaled to it; a GIF never is", () => {
  assert.deepEqual(scaledSize("png", 4_000, 3_000), { width: 2_000, height: 1_500 });
  assert.deepEqual(scaledSize("jpeg", 1_000, 5_000), { width: 400, height: 2_000 });
  assert.deepEqual(scaledSize("webp", 30_000, 10), { width: 2_000, height: 1 }, "never 0 px");
  assert.equal(scaledSize("png", 2_000, 2_000), null);
  assert.equal(scaledSize("gif", 4_000, 4_000), null);
});
