import assert from "node:assert/strict";
import test from "node:test";

import { parseUploadedSmpLog, simulateReclaimPolicy } from "../kernel-lab/parser.js";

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
