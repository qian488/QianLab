import { expect, test } from "@playwright/test";

test("renders real QEMU traces across all four Kernel Lab views and supports log upload", async ({ page }) => {
  await page.goto("/web/kernel-lab/");
  await expect(page.locator("#loadError")).toBeHidden();

  // View 1: SMP Concurrency, Off-Lock Storage & TLB Shootdown
  await expect(page.locator("#smpTitle")).toContainText("R15 双核锁外存储");
  await expect(page.locator("#smpSwimlane .swimlane-row")).not.toHaveCount(0);
  await page.locator("#smpNextBtn").click();
  await expect(page.locator("#smpStepCounter")).toContainText(/^2 \//);

  // Switch scenario to R22 2-CPU SMP-HTTPD + QianFS and then TLB Shootdown
  await page.locator("#smpScenarioSelect").selectOption("1");
  await expect(page.locator("#smpTitle")).toContainText("R22 双核锁外 HTTP 服务端");
  await expect(page.locator("#smpKpis")).toContainText("7643 → 7643");
  await page.locator("#smpScenarioSelect").selectOption("2");
  await expect(page.locator("#smpTitle")).toContainText("TLB Shootdown");
  await expect(page.locator("#smpKpis")).toContainText("7646 → 7646");

  // Upload a custom local QEMU SMP log
  const customLog = [
    "smp-root: register root=0x202000 incarnation=1",
    "smp-concurrent: process dispatch cpu=0 pid=1 seq=1 root=0x202000",
    "smp-concurrent: off-lock storage cpu=0 pid=1 seq=1 reply=12",
    "smp-concurrent: complete cpus=2 pages-before=7643 pages-after=7643",
  ].join("\n");
  await page.locator("#logFileInput").setInputFiles({
    name: "my-qemu.log",
    mimeType: "text/plain",
    buffer: Buffer.from(customLog),
  });
  await expect(page.locator("#smpTitle")).toContainText("导入日志 · my-qemu.log");
  await expect(page.locator("#smpSwimlane .swimlane-row")).toHaveCount(3);

  // View 2: VM Pressure, Fork COW & FIFO vs Clock comparison
  await page.locator('#viewTabs button[data-view="vm"]').click();
  await expect(page.locator("#view-vm")).toBeVisible();
  await page.locator("#vmNextBtn").click();
  await expect(page.locator("#vmStepCounter")).toContainText(/^2 \//);

  await page.locator('#vmModeButtons button[data-vm-mode="fork"]').click();
  await expect(page.locator("#vmStage")).toContainText("PID 1 (Parent)");

  await page.locator('#vmModeButtons button[data-vm-mode="reclaim"]').click();
  await expect(page.locator("#reclaimCompare")).toContainText("QEMU 实测缺页 7");
  await expect(page.locator("#reclaimCompare")).toContainText("QEMU 实测缺页 6");

  // View 3: QianFS Disk Heatmap & Crash Recovery (including R17 single-indirect block)
  await page.locator('#viewTabs button[data-view="qfs"]').click();
  await expect(page.locator("#qfsHeatmap .sector-cell")).toHaveCount(256);
  await expect(page.locator("#qfsHeatmap .sector-cell.sec-indirect")).toHaveCount(1);
  await expect(page.locator("#qfsInodeList")).toContainText("QIAN-HERO-V1");
  await expect(page.locator("#qfsInodeList")).toContainText("big.bin");
  await expect(page.locator("#qfsInodeList")).toContainText("indirect LBA");

  // Advance to Stage 3A (Committed journal seq=99) and Stage 3B (Replayed)
  await page.locator("#qfsStagePills button").nth(2).click();
  await expect(page.locator("#qfsJournalBadge")).toContainText("已提交待回放");
  await page.locator('#qfsHeatmap .sector-cell').nth(16).click();
  await expect(page.locator("#qfsSectorHex")).toContainText("QFSJRNL1");

  await page.locator("#qfsStagePills button").nth(3).click();
  await expect(page.locator("#qfsInodeList")).toContainText("QIAN-REPLAY!");

  await page.locator("#qfsStagePills button").nth(4).click();
  await expect(page.locator("#qfsJournalBadge")).toContainText("残缺未提交");

  await page.locator("#qfsStagePills button").nth(5).click();
  await expect(page.locator("#qfsJournalBadge")).toContainText("CLEAN");
  await expect(page.locator("#qfsInodeList")).toContainText("QIAN-REPLAY!");

  // View 4: VirtIO-Blk Split-Virtqueue DMA
  await page.locator('#viewTabs button[data-view="virtio"]').click();
  await expect(page.locator("#virtioKpis")).toContainText("0x1af4:0x1001");
  await page.locator("#virtioNextBtn").click();
  await page.locator("#virtioNextBtn").click();
  await expect(page.locator("#virtioPhaseTitle")).toContainText("步骤 3 / 6");
  await expect(page.locator("#virtioDiagram")).toContainText("idx=1");

  // View 5: VirtIO-Net & Ethernet/ARP/IPv4/ICMP/UDP packet stack
  await page.locator('#viewTabs button[data-view="net"]').click();
  await expect(page.locator("#netKpis")).toContainText("0x1af4:0x1000");
  await expect(page.locator("#netKpis")).toContainText("52:54:00:12:34:56");
  await expect(page.locator("#netPacketPills button")).toHaveCount(6);
  await page.locator("#netPacketPills button").nth(5).click();
  await expect(page.locator("#netPayload")).toContainText("QIAN-UDP-PONG-R18");

  // View 6: QianOS 2.0 End-to-End Pipeline (Net -> VFS -> QianFS v2 -> Offline Exec & VM)
  await page.locator('#viewTabs button[data-view="pipeline"]').click();
  await expect(page.locator("#pipeKpis")).toContainText("d24ada7e");
  await expect(page.locator("#pipeStagePills button")).toHaveCount(6);
  await page.locator("#pipeStagePills button").nth(4).click();
  await expect(page.locator("#pipeLogBox")).toContainText("/disk/bin/native.elf");
  await page.locator("#pipeStagePills button").nth(5).click();
  await expect(page.locator("#pipeLogBox")).toContainText("hash=d24ada7e");

  // View 7: RFC 793 TCP State Machine & HTTP/1.0 Client (R20)
  await page.locator('#viewTabs button[data-view="tcp"]').click();
  await expect(page.locator("#tcpKpis")).toContainText("status=200");
  await expect(page.locator("#tcpKpis")).toContainText("body=2048 B");
  await expect(page.locator("#tcpStateBadge")).toContainText("SYN_SENT");
  await page.locator("#tcpNextBtn").click();
  await expect(page.locator("#tcpStateBadge")).toContainText("ESTABLISHED");
  await page.locator("#tcpConnSelect").selectOption("1");
  await expect(page.locator("#tcpKpis")).toContainText("body=5012 B");
  await expect(page.locator("#tcpKpis")).toContainText("hash=d24ada7e");
  await page.locator("#tcpLadder .tcp-row").last().click();
  await expect(page.locator("#tcpStateBadge")).toContainText("CLOSED");

  // View 8: QianOS 2.0 Passive-Open TCP Server & Ring-3 /bin/httpd (R21)
  await page.locator('#viewTabs button[data-view="httpd"]').click();
  await expect(page.locator("#httpdKpis")).toContainText("status=200");
  await expect(page.locator("#httpdStateBadge")).toContainText("LISTEN");
  await page.locator("#httpdNextBtn").click();
  await expect(page.locator("#httpdStateBadge")).toContainText("SYN_RCVD");
  await page.locator("#httpdConnSelect").selectOption("1");
  await expect(page.locator("#httpdKpis")).toContainText("body=5012 B");
  await expect(page.locator("#httpdKpis")).toContainText("4 片");
  await page.locator("#httpdConnSelect").selectOption("2");
  await expect(page.locator("#httpdKpis")).toContainText("status=404");
  await page.locator("#httpdLadder .tcp-row").last().click();
  await expect(page.locator("#httpdStateBadge")).toContainText("CLOSED");

  // Switch View 8 to R22 2-CPU SMP + Dynamic JSON API mode
  await page.locator('#httpdModeButtons button[data-httpd-mode="smp"]').click();
  await expect(page.locator("#httpdConnSelect")).toContainText("/api/status");
  await expect(page.locator("#httpdConnSelect")).toContainText("/api/files");
  await expect(page.locator("#httpdConnSelect")).toContainText("/live.txt");
  await page.locator("#httpdConnSelect").selectOption("3");
  await expect(page.locator("#httpdKpis")).toContainText("body=5012 B");
  await expect(page.locator("#httpdKpis")).toContainText("7643 → 7643");

  // View 9: Interactive Buddy+Slab, Fault Injection & Custom FIFO/Clock/LRU Sandboxes (R27)
  await page.locator('#viewTabs button[data-view="sandbox"]').click();
  await expect(page.locator("#view-sandbox")).toBeVisible();
  await expect(page.locator("#buddyGrid .buddy-cell")).toHaveCount(256);
  await page.locator('#buddyActionButtons button[data-buddy-order="2"]').click();
  await expect(page.locator("#buddyKpis")).toContainText("252 / 256");
  await page.locator("#buddySlabAllocBtn").click();
  await expect(page.locator("#buddyKpis")).toContainText("4 objs");

  await page.locator('#sandboxModeButtons button[data-sb-mode="fault"]').click();
  await page.locator('#faultQfsButtons button[data-crash="journal-torn"]').click();
  await expect(page.locator("#faultQfsResult")).toContainText("TORN");
  await expect(page.locator("#faultTcpLadder")).toContainText("RETX #2");

  await page.locator('#sandboxModeButtons button[data-sb-mode="vmcustom"]').click();
  await expect(page.locator("#customVmCompare")).toContainText("LRU");
  await expect(page.locator("#customVmCompare")).toContainText("缺页 6");

  // View 10: R11-R26 TSC Flamegraph, Milestone Cards & Live QEMU SSE Bridge (R27)
  await page.locator('#viewTabs button[data-view="evolution"]').click();
  await expect(page.locator("#view-evolution")).toBeVisible();
  await expect(page.locator("#evoFlame")).toContainText("-97.0%");
  await expect(page.locator("#evoFlame")).toContainText("3.25×");
  await expect(page.locator("#evoCards")).toContainText("libqian.so");
  await expect(page.locator("#evoCards")).toContainText("/bin/qianc");
  await expect(page.locator("#evoCards")).toContainText("pci_irqs=");

  // Connect live SSE telemetry stream and verify real QEMU Release lines arrive
  await page.locator("#liveConnectBtn").click();
  await expect(page.locator("#liveLogBox")).toContainText("buddy:", { timeout: 10_000 });
  await expect(page.locator("#liveLineCount")).not.toHaveText("0 行");
});
