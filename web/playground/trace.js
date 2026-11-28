const historyLimit = 24;
const buttonNames = [[1, "↑"], [2, "↓"], [4, "←"], [8, "→"], [16, "动作"]];
const instructionPage = 60;

function element(tag, text = "", className = "") {
  const node = document.createElement(tag);
  node.textContent = text;
  if (className) node.className = className;
  return node;
}

function showValue(value) {
  if (value === undefined) return "—";
  const text = JSON.stringify(value);
  return text.length > 120 ? text.slice(0, 119) + "…" : text;
}

function describeCall(call) {
  const args = call.args.map(showValue).join(", ");
  return `${call.name}(${args})${call.returned ? ` → ${showValue(call.result)}` : ""}`;
}

function groupSteps(steps) {
  const groups = new Map();
  const calls = new Map();
  for (const step of steps) {
    const key = `${step.function}:${step.line ?? 0}`;
    if (!groups.has(key)) {
      groups.set(key, {
        function: step.function, line: step.line, column: step.column,
        steps: [], changes: new Map(), calls: [], branches: new Set(),
      });
    }
    const group = groups.get(key);
    group.steps.push(step);
    if (step.change) group.changes.set(step.change.name, step.change);
    if (typeof step.branch === "boolean") group.branches.add(step.branch);
    if (step.effect) group.effect = step.effect;
    if (step.error) group.error = step.error;
    if (step.call) {
      const call = { ...step.call };
      if (call.returned && step.instruction === "Return") {
        const entered = calls.get(step.depth - 1);
        if (entered?.name === call.name) {
          Object.assign(entered, { returned: true, result: call.result });
          calls.delete(step.depth - 1);
        } else if (group.calls.length < 2) {
          group.calls.push(call);
        }
      } else {
        if (group.calls.length < 2) group.calls.push(call);
        if (!call.returned) calls.set(step.depth, call);
      }
    }
  }
  return Array.from(groups.values()).filter((group) =>
    group.changes.size || group.calls.length || group.branches.size || group.effect || group.error);
}

export function createFrameTrace(ui, { readSource, preview, markPixel, canvasWidth }) {
  let history = [];
  let selected;
  let rendered;
  let sequence = 0;

  function showSource(line, column) {
    const source = readSource().split(/\r?\n/);
    const rows = [];
    if (line && source[line - 1] !== undefined) {
      for (let index = Math.max(0, line - 3); index < Math.min(line + 2, source.length); index += 1) {
        const row = element("div", "", "trace-source-row");
        row.dataset.line = index + 1;
        const code = element("code", source[index] || " ");
        row.append(element("span", String(index + 1)), code);
        if (index + 1 === line) {
          row.setAttribute("aria-current", "true");
          if (column) row.title = `第 ${column} 列`;
        }
        rows.push(row);
      }
    }
    ui.traceSource.replaceChildren(...rows);
  }

  function showPixel(entry, x, y, color) {
    const actualColor = entry.pixels?.[y * canvasWidth + x];
    if (actualColor === undefined) return;
    if (history.at(-1) !== entry) select(entry);
    markPixel(x, y);
    ui.tracePixelView.hidden = false;
    const actual = actualColor === color ? "" : ` · 画面色号 ${actualColor}`;
    ui.tracePixelStatus.textContent = `像素 (${x}, ${y}) · 色号 ${color}${actual}`;
  }

  function effectLabel(entry, effect) {
    const { type, args } = effect;
    if (type === "render.pixel" && entry.pixels) {
      const [x, y, color] = args;
      const button = element("button", `像素 (${x}, ${y}) · 色号 ${color}`, "trace-pixel-link");
      button.dataset.x = x;
      button.dataset.y = y;
      button.addEventListener("click", () => showPixel(entry, x, y, color));
      return button;
    }
    return element("span", `${type}(${args.map(showValue).join(", ")})`);
  }

  function changeLabel(change) {
    const item = element("span", `${change.name} ${showValue(change.before)} → ${showValue(change.after)}`, "trace-change");
    item.dataset.name = change.name;
    return item;
  }

  function describeInstruction(entry, step) {
    const item = element("li", "", "trace-instruction");
    if (ui.traceView.value === "execution" && step.line) {
      item.append(sourceButton(step.line, step.column));
    }
    item.append(
      element("code", `${step.function} · PC ${step.pc} · ${step.instruction}`),
      element("span", `调用深度 ${step.depth} · 栈 ${step.stackBeforeDepth} ${showValue(step.stackBefore)} → ${step.stackAfterDepth} ${showValue(step.stackAfter)}`),
    );
    if (step.change) item.append(changeLabel(step.change));
    if (typeof step.branch === "boolean") item.append(element("span", `条件 ${step.branch}`));
    if (step.call) item.append(element("span", describeCall(step.call), "trace-call"));
    if (step.effect) item.append(effectLabel(entry, step.effect));
    if (step.error) item.append(element("span", step.error, "trace-error"));
    return item;
  }

  function instructionsPage(entry, steps, onOpen) {
    const instructions = element("ol");
    const more = element("button", "显示更多指令");
    let count = 0;

    function loadPage() {
      const page = steps.slice(count, count + instructionPage);
      instructions.append(...page.map((step) => describeInstruction(entry, step)));
      count += page.length;
      more.hidden = count === steps.length;
    }

    onOpen(() => { if (count === 0) loadPage(); });
    more.addEventListener("click", loadPage);
    return [instructions, more];
  }

  function instructionDetails(entry, group) {
    const details = element("details");
    const [instructions, more] = instructionsPage(entry, group.steps, (loadPage) => {
      details.addEventListener("toggle", () => { if (details.open) loadPage(); });
    });
    details.append(element("summary", `查看 ${group.steps.length} 条指令`), instructions, more);
    return details;
  }

  function sourceButton(line, column) {
    const button = element("button", `第 ${line} 行`, "trace-source-link");
    button.addEventListener("click", () => showSource(line, column));
    return button;
  }

  function rowLabel(entry, group) {
    const row = element("li", "", "trace-row");
    const header = element("div", "", "trace-row-heading");
    if (group.line) {
      row.dataset.line = group.line;
      header.append(sourceButton(group.line, group.column));
    }
    header.append(element("code", group.function));
    const facts = element("div", "", "trace-facts");
    facts.append(...Array.from(group.changes.values()).slice(0, 3).map(changeLabel));
    for (const branch of group.branches) facts.append(element("span", `条件 ${branch}`, "trace-branch"));
    for (const call of group.calls) facts.append(element("span", describeCall(call), "trace-call"));
    if (group.effect) facts.append(effectLabel(entry, group.effect));
    if (group.error) facts.append(element("span", group.error, "trace-error"));
    row.append(header);
    if (facts.children.length) row.append(facts);
    row.append(instructionDetails(entry, group));
    return row;
  }

  function options() {
    const entries = history.map((entry) => {
      const option = element("option", entry.label);
      option.value = entry.id;
      return option;
    });
    ui.traceFrameSelect.replaceChildren(...entries);
    ui.traceFrameSelect.value = selected?.id ?? history.at(-1)?.id ?? "";
    ui.traceFrameSelect.disabled = !entries.length;
    ui.traceReturnLive.disabled = !selected;
  }

  function render(entry) {
    if (!entry) return;
    options();
    if (rendered === entry) return;
    rendered = entry;
    const { trace } = entry;
    ui.traceEmpty.hidden = true;
    ui.traceContent.hidden = false;
    const buttons = buttonNames.filter(([bit]) => trace.buttons & bit).map(([, label]) => label);
    ui.traceInput.textContent = `按键 ${trace.buttons} · ${buttons.join(" + ") || "无输入"}`;
    const coverage = [`${trace.steps.length} 条指令`];
    if (!trace.fromFrameStart) coverage.push("从当前指令开始");
    if (!trace.complete) coverage.push("未提交新画面");
    if (trace.truncated) coverage.push("已达到记录上限");
    ui.traceCoverage.textContent = coverage.join(" · ");
    ui.tracePixelStatus.textContent = "";
    ui.tracePixelView.hidden = true;
    markPixel();
    const startingLine = trace.steps.find((step) => step.line && step.call?.name === "buttons") ??
      trace.steps.find((step) => step.line && (step.change || step.call || step.branch !== undefined ||
        step.error || (step.effect && step.effect.type !== "render.present"))) ??
      trace.steps.find((step) => step.line);
    showSource(startingLine?.line, startingLine?.column);
    if (ui.traceView.value === "execution") {
      const ordered = element("li", "", "trace-ordered");
      ordered.append(...instructionsPage(entry, trace.steps, (loadPage) => loadPage()));
      ui.traceRows.replaceChildren(ordered);
    } else {
      const groups = groupSteps(trace.steps);
      const isPresent = (group) => group.effect?.type === "render.present";
      const orderedGroups = [...groups.filter((group) => !isPresent(group)), ...groups.filter(isPresent)];
      const rows = orderedGroups.map((group) => rowLabel(entry, group));
      ui.traceRows.replaceChildren(...(rows.length ? rows : [element("li", "本次可在按执行顺序中查看指令。", "trace-row")]));
    }
    ui.traceRows.scrollTop = 0;
  }

  function select(entry) {
    selected = entry;
    preview(entry);
    render(entry ?? history.at(-1));
    if (!entry) {
      markPixel();
      ui.tracePixelStatus.textContent = "";
      ui.tracePixelView.hidden = true;
    }
  }

  ui.traceFrameSelect.addEventListener("change", () => {
    const entry = history.find(({ id }) => id === ui.traceFrameSelect.value);
    select(entry === history.at(-1) ? undefined : entry);
  });
  ui.traceReturnLive.addEventListener("click", () => select());
  ui.traceView.addEventListener("change", () => {
    rendered = undefined;
    render(selected ?? history.at(-1));
  });

  return {
    record(trace, snapshot, playing) {
      const id = trace.complete ? String(trace.frame) : `command-${++sequence}`;
      const label = trace.complete ? `第 ${trace.frame} 帧` : `执行至第 ${trace.frame} 帧`;
      history.push({ id, label, trace, ...snapshot });
      if (history.length > historyLimit) history.splice(history[0] === (selected ?? rendered) ? 1 : 0, 1);
      if (!playing || selected) render(selected ?? history.at(-1));
    },
    refresh() {
      render(selected ?? history.at(-1));
    },
    inspectPixel(x, y) {
      const entry = selected ?? rendered;
      if (!entry?.pixels || !entry.trace.complete || entry.trace.truncated) return false;
      const step = entry.trace.steps.findLast(({ effect }) =>
        effect?.type === "render.screen" ||
        (effect?.type === "render.pixel" && effect.args[0] === x && effect.args[1] === y));
      if (!step) return false;
      const drawnColor = step.effect.args.at(-1);
      showPixel(entry, x, y, drawnColor);
      showSource(step.line, step.column);
      return true;
    },
    reset(recording) {
      history = [];
      selected = undefined;
      rendered = undefined;
      sequence = 0;
      ui.traceFrameSelect.replaceChildren(element("option", "暂无记录"));
      ui.traceFrameSelect.disabled = true;
      ui.traceReturnLive.disabled = true;
      ui.traceContent.hidden = true;
      ui.traceEmpty.hidden = false;
      ui.traceEmpty.textContent = recording ? "事件回放显示已保存的画面和输出。" : "运行 Qian 脚本后，这里会显示 VM 的执行记录。";
      ui.traceRows.replaceChildren();
      ui.traceSource.replaceChildren();
      preview();
      markPixel();
    },
  };
}
