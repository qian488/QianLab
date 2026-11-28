export function parseEvents(source) {
  const trimmed = source.trim();
  if (!trimmed) throw new Error("事件文件为空。");

  let data;
  try {
    data = JSON.parse(trimmed);
  } catch {
    data = trimmed.split(/\r?\n/).filter((line) => line.trim()).map((line, index) => {
      try {
        return JSON.parse(line);
      } catch {
        throw new Error(`第 ${index + 1} 条 NDJSON 事件无法解析。`);
      }
    });
  }
  if (typeof data?.type === "string") data = [data];
  const events = Array.isArray(data) ? data : data?.events;
  if (!Array.isArray(events) || events.length === 0 || events.some((event) => typeof event?.type !== "string")) {
    throw new Error("请输入事件数组、带 events 字段的对象或 NDJSON 事件。");
  }
  return events;
}
