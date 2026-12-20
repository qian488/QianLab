// Pure interactive kernel algorithm & fault-injection sandboxes for Kernel Lab View 9.

export const BUDDY_MAX_ORDER = 8;
export const BUDDY_TOTAL_PAGES = 1 << BUDDY_MAX_ORDER; // 256 pages = 1 MiB

export class BuddySandbox {
  constructor(basePhys = 0x400000) {
    this.basePhys = basePhys;
    this.reset();
  }

  reset() {
    this.freeLists = Array.from({ length: BUDDY_MAX_ORDER + 1 }, () => []);
    this.freeLists[BUDDY_MAX_ORDER].push(0);
    this.allocated = new Map(); // idx -> { order, kind }
    this.splits = 0;
    this.coalesces = 0;
    this.freePages = BUDDY_TOTAL_PAGES;
    this.slabPages = []; // [{ idx, objs: number }]
    this.slabActive = 0;
    this.log = ["buddy: init order=8 pages=256 base=0x400000"];
  }

  alloc(order, kind = "buddy") {
    if (order < 0 || order > BUDDY_MAX_ORDER) return null;
    let cur = -1;
    for (let o = order; o <= BUDDY_MAX_ORDER; o += 1) {
      if (this.freeLists[o].length > 0) {
        cur = o;
        break;
      }
    }
    if (cur === -1) return null;
    const idx = this.freeLists[cur].pop();
    while (cur > order) {
      cur -= 1;
      const right = idx + (1 << cur);
      this.freeLists[cur].push(right);
      this.splits += 1;
      this.log.push(`buddy: split order=${cur + 1}->${cur} left=p${idx} right=p${right}`);
    }
    this.allocated.set(idx, { order, kind });
    this.freePages -= 1 << order;
    this.log.push(`buddy: alloc order=${order} pages=${1 << order} idx=p${idx} free=${this.freePages}`);
    return idx;
  }

  free(idx) {
    const rec = this.allocated.get(idx);
    if (!rec) return false;
    this.allocated.delete(idx);
    let order = rec.order;
    this.freePages += 1 << order;
    this.log.push(`buddy: free order=${order} idx=p${idx} free=${this.freePages}`);

    let curIdx = idx;
    while (order < BUDDY_MAX_ORDER) {
      const buddy = curIdx ^ (1 << order);
      const pos = this.freeLists[order].indexOf(buddy);
      if (pos === -1) break;
      this.freeLists[order].splice(pos, 1);
      curIdx = Math.min(curIdx, buddy);
      order += 1;
      this.coalesces += 1;
      this.log.push(`buddy: coalesce order=${order - 1}->${order} base=p${curIdx}`);
    }
    this.freeLists[order].push(curIdx);
    return true;
  }

  slabAlloc(count = 4) {
    let done = 0;
    for (let i = 0; i < count; i += 1) {
      let slab = this.slabPages.find((s) => s.objs < 16);
      if (!slab) {
        const idx = this.alloc(0, "slab");
        if (idx === null) break;
        slab = { idx, objs: 0 };
        this.slabPages.push(slab);
        this.log.push(`slab: grow size=256B page=p${idx} cap=16`);
      }
      slab.objs += 1;
      this.slabActive += 1;
      done += 1;
    }
    return done;
  }

  slabFree(count = 4) {
    let freed = 0;
    for (let i = 0; i < count && this.slabPages.length > 0; i += 1) {
      const slab = this.slabPages[this.slabPages.length - 1];
      slab.objs -= 1;
      this.slabActive -= 1;
      freed += 1;
      if (slab.objs === 0) {
        this.slabPages.pop();
        this.log.push(`slab: reclaim size=256B page=p${slab.idx} -> Buddy`);
        this.free(slab.idx);
      }
    }
    return freed;
  }

  snapshotPages() {
    const pages = new Array(BUDDY_TOTAL_PAGES).fill("free");
    for (const [idx, rec] of this.allocated.entries()) {
      const len = 1 << rec.order;
      const cls = rec.kind === "slab" ? "slab" : `ord-${Math.min(rec.order, 4)}`;
      for (let i = 0; i < len; i += 1) {
        pages[idx + i] = cls;
      }
    }
    return pages;
  }
}

export function simulateQfsCrash(faultStage) {
  switch (faultStage) {
    case "data-midwrite":
      return {
        stage: "数据块写盘途中断电 (data=ordered)",
        journalState: "EMPTY (未写日志头)",
        crcStatus: "主元数据未变更 · 超级块 CRC32 合法",
        recoveryAction: "直接干净挂载 (status=0)，半成品未引用数据块被位图自动忽略，旧文件 100% 完好。",
        finalFile: "QIAN-HERO-V1 (原版本完整保留)",
        safe: true,
      };
    case "journal-torn":
      return {
        stage: "日志头撕裂写入断电 (seq=100 未提交)",
        journalState: "TORN (header_crc 校验失败)",
        crcStatus: "LBA 16 header_crc != calc_crc32 -> 拒绝回放",
        recoveryAction: "内核清零残缺日志头并返回 status=2 (discarded)，彻底阻止脏元数据污染主盘。",
        finalFile: "QIAN-REPLAY! (上一已提交版本毫发无损)",
        safe: true,
      };
    case "journal-committed":
      return {
        stage: "日志已提交、主盘未落盘前断电 (seq=99)",
        journalState: "COMMITTED (双 CRC32 均通过)",
        crcStatus: "LBA 16 header_crc OK + LBA 17.. data_crc OK",
        recoveryAction: "冷重启挂载自动将 LBA 17.. 重放至目标主扇区并清零日志，返回 status=1 (replayed)。",
        finalFile: "QIAN-REPLAY! (新事务原子生效)",
        safe: true,
      };
    case "post-checkpoint":
    default:
      return {
        stage: "主盘已落盘、日志清零完成后断电",
        journalState: "CLEAN (日志区已归零)",
        crcStatus: "超级块 & 数据区均一致",
        recoveryAction: "冷重启零开销直接挂载 (status=0)，无需回放。",
        finalFile: "QIAN-REPLAY! (持久化完成)",
        safe: true,
      };
  }
}

export function simulateTcpDrop({ dropSeg = 2, outOfOrder = false } = {}) {
  const segSizes = [1440, 1440, 1440, 818];
  const steps = [];
  let seq = 1000;
  let rcvNxt = 1000;
  let retransmits = 0;

  steps.push({ dir: "TX", flags: "SYN|ACK", note: "被动打开完成三次握手 · ESTABLISHED (MSS=1440 B)" });
  for (let idx = 0; idx < segSizes.length; idx += 1) {
    const num = idx + 1;
    const len = segSizes[idx];
    const segSeq = seq;
    seq += len;

    if (num === dropSeg) {
      steps.push({
        dir: "DROP",
        flags: `PSH|ACK #${num}`,
        note: `注入丢包！seq=${segSeq} len=${len} 在链路中丢失，发送方 snd_una 停留在 ${rcvNxt}`,
      });
      if (outOfOrder && idx + 1 < segSizes.length) {
        steps.push({
          dir: "RX",
          flags: "DUP-ACK",
          note: `后续乱序分片到达 -> 接收方立即回发 Dup-ACK (ack=${rcvNxt}) 触发快速恢复`,
        });
      }
      retransmits += 1;
      steps.push({
        dir: "TX",
        flags: `RETX #${num}`,
        note: `重传分片 #${num} (seq=${segSeq} len=${len}) -> 对端按序接收并推进 rcv_nxt=${segSeq + len}`,
      });
      rcvNxt = segSeq + len;
      steps.push({
        dir: "RX",
        flags: "ACK",
        note: `收到累计确认 ACK (ack=${rcvNxt})，滑动窗口继续推进`,
      });
    } else {
      steps.push({
        dir: "TX",
        flags: `PSH|ACK #${num}`,
        note: `发送分片 #${num} (seq=${segSeq} len=${len})`,
      });
      rcvNxt = segSeq + len;
      steps.push({
        dir: "RX",
        flags: "ACK",
        note: `收到确认 ACK (ack=${rcvNxt})`,
      });
    }
  }
  steps.push({ dir: "TX", flags: "FIN|ACK", note: "4 片 5,138 B 全部确认 -> FIN_WAIT_1 -> FIN_WAIT_2 -> CLOSED" });
  return { totalBytes: 5138, retransmits, steps };
}

export function simulateLruPolicy(budget, sequence) {
  const frames = []; // ordered oldest -> newest
  let faults = 0;
  let evictions = "";
  const steps = [];
  for (const ch of sequence) {
    const idx = frames.indexOf(ch);
    if (idx !== -1) {
      frames.splice(idx, 1);
      frames.push(ch);
      steps.push({ page: ch, hit: true, evicted: null, frames: [...frames] });
    } else {
      faults += 1;
      let evicted = null;
      if (frames.length >= budget) {
        evicted = frames.shift();
        evictions += evicted;
      }
      frames.push(ch);
      steps.push({ page: ch, hit: false, evicted, frames: [...frames] });
    }
  }
  return { policy: "lru", budget, sequence, faults, evictions, steps };
}
