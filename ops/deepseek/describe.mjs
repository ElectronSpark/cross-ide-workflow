export function describePick(pick) {
  if (pick === null || typeof pick !== "object" || Array.isArray(pick)) {
    throw new TypeError("Expected an object");
  }

  const { executor, model, fallback } = pick;
  if (
    (executor !== "codex" && executor !== "deepseek-harness") ||
    typeof model !== "string" ||
    typeof fallback !== "boolean"
  ) {
    throw new TypeError("Invalid pick");
  }

  const trimmedModel = model.trim();
  if (trimmedModel === "" || /[\r\n]/.test(trimmedModel)) {
    throw new TypeError("Invalid model");
  }

  const executorName = executor === "codex" ? "Codex" : "DeepSeek Harness";
  const prefix = fallback ? "已切换 · " : "";
  return `${prefix}${executorName} ${trimmedModel}`;
}
