import assert from "node:assert/strict";
import test from "node:test";

import { parseUploadedSmpLog, simulateReclaimPolicy } from "../kernel-lab/parser.js";
import { BuddySandbox, simulateLruPolicy, simulateQfsCrash, simulateTcpDrop } from "../kernel-lab/sandbox.js";

test("simulateReclaimPolicy matches QianOS QEMU FIFO vs Clock ground truth on ABCDEBFB", () => {
  const fifo4 = simulateReclaimPolicy("fifo", 4, "ABCDEBFB");
  assert.equal(fifo4.faults, 7);
  assert.equal(fifo4.evictions, "ABC");

  const clock4 = simulateReclaimPolicy("clock", 4, "ABCDEBFB");
  assert.equal(clock4.faults, 6);
  assert.equal(clock4.evictions, "AC");

  const fifo2 = simulateReclaimPolicy("fifo", 2, "ABCDEBFB");
  assert.equal(fifo2.faults, 7);
  assert.equal(fifo2.evictions, "ABCDE");
});

test("parseUploadedSmpLog extracts SMP dispatches, off-lock storage, shootdown and page conservation", () => {
  const sample = [
    "smp-root: register root=0x202000 incarnation=1",
    "smp-concurrent: process dispatch cpu=0 pid=1 seq=1 root=0x202000",
    "smp-concurrent: process stop cpu=0 pid=1 seq=1 ticks=0 vector=0x80 local-queries=0",
    "smp-concurrent: off-lock storage cpu=0 pid=1 seq=1 reply=8",
    "smp-concurrent: vmem shootdown cpu=0 target=1 pid=1 root=0x202000 address=0x601ff000 pages=2 generation=1 op=unmap",
    "smp-concurrent: vmem ack cpu=0 target=1 pid=1 root=0x202000 address=0x601ff000 pages=2 generation=1 op=unmap ack=invlpg",
    "smp-concurrent: complete cpus=2 pages-before=7643 pages-after=7643",
  ].join("\n");

  const parsed = parseUploadedSmpLog(sample, "custom.log");
  assert.equal(parsed.summary.dispatches, 1);
  assert.equal(parsed.summary.off_lock_storage, 1);
  assert.equal(parsed.summary.shootdowns, 1);
  assert.equal(parsed.pages_before, 7643);
  assert.equal(parsed.pages_after, 7643);
  assert.equal(parsed.events.length, 6);
});

test("parseUploadedSmpLog rejects unrelated logs with a clear error", () => {
  assert.throws(() => parseUploadedSmpLog("hello world\n", "empty.log"), /未在 empty\.log 中识别到/);
});

test("BuddySandbox splits, allocates 256B slabs, frees, and coalesces back to Order 8", () => {
  const b = new BuddySandbox();
  assert.equal(b.freePages, 256);
  const p2 = b.alloc(2);
  assert.equal(p2, 0);
  assert.equal(b.freePages, 252);
  assert.ok(b.splits >= 6);

  const allocObjs = b.slabAlloc(20);
  assert.equal(allocObjs, 20);
  assert.equal(b.slabPages.length, 2);
  assert.equal(b.freePages, 250);

  const freedObjs = b.slabFree(20);
  assert.equal(freedObjs, 20);
  assert.equal(b.slabPages.length, 0);
  assert.equal(b.freePages, 252);

  assert.equal(b.free(p2), true);
  assert.equal(b.freePages, 256);
  assert.equal(b.freeLists[8].length, 1);
  assert.equal(b.coalesces, b.splits);
});

test("simulateQfsCrash covers all 4 crash points safely", () => {
  for (const stage of ["data-midwrite", "journal-torn", "journal-committed", "post-checkpoint"]) {
    const res = simulateQfsCrash(stage);
    assert.equal(res.safe, true);
    assert.ok(res.recoveryAction.length > 0);
  }
  assert.match(simulateQfsCrash("journal-torn").journalState, /TORN/);
  assert.match(simulateQfsCrash("journal-committed").journalState, /COMMITTED/);
});

test("simulateTcpDrop injects packet drop and optional out-of-order Dup-ACK retransmit", () => {
  const clean = simulateTcpDrop({ dropSeg: 0, outOfOrder: false });
  assert.equal(clean.retransmits, 0);
  assert.equal(clean.totalBytes, 5138);

  const dropped = simulateTcpDrop({ dropSeg: 2, outOfOrder: true });
  assert.equal(dropped.retransmits, 1);
  assert.ok(dropped.steps.some((s) => s.dir === "DROP" && s.flags.includes("#2")));
  assert.ok(dropped.steps.some((s) => s.flags === "DUP-ACK"));
  assert.ok(dropped.steps.some((s) => s.flags === "RETX #2"));
});

test("simulateLruPolicy computes exact faults and evictions on ABCDEBFB", () => {
  const lru4 = simulateLruPolicy(4, "ABCDEBFB");
  assert.equal(lru4.faults, 6);
  assert.equal(lru4.evictions, "AC");
  assert.equal(lru4.steps.length, 8);
});
