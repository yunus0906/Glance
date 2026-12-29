const LLM_CONFIG_FIELDS = ["baseUrl", "apiKey", "model", "prompt", "autoPrompt"];
const TRIMMED_FIELDS = new Set(["baseUrl", "apiKey", "model"]);

/** Build a settings snapshot from the current (possibly unfocused) form values. */
export function llmConfigFromInputValues(values = {}) {
  const config = {};
  for (const field of LLM_CONFIG_FIELDS) {
    const raw = values[field] == null ? "" : String(values[field]);
    config[field] = TRIMMED_FIELDS.has(field) ? raw.trim() : raw;
  }
  return config;
}

export function sameLlmConfig(left, right) {
  if (!left || !right) return false;
  return LLM_CONFIG_FIELDS.every((field) => left[field] === right[field]);
}

export function readableLlmCheckError(error, fallback = "未知错误") {
  let message = "";
  if (typeof error === "string") {
    message = error;
  } else if (error && typeof error.message === "string") {
    message = error.message;
  } else if (error != null) {
    message = String(error);
  }
  return message.trim() || fallback;
}

export function formatLlmCheckResult(result) {
  const ok = result?.ok === true;
  const message = result && typeof result.message === "string" ? result.message.trim() : "";
  return {
    tone: ok ? "success" : "error",
    text: `${ok ? "✓" : "✗"} ${message || (ok ? "连接成功" : "未提供失败原因")}`,
  };
}
