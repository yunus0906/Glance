import test from "node:test";
import assert from "node:assert/strict";

import {
  formatLlmCheckResult,
  llmConfigFromInputValues,
  readableLlmCheckError,
  sameLlmConfig,
} from "./llm-check.mjs";

test("检验前从全部输入框取当前值，连接字段去空白、提示词原样保留", () => {
  const snapshot = llmConfigFromInputValues({
    baseUrl: "  https://example.com/v1/chat/completions  ",
    apiKey: "  sk-test  ",
    model: "  model-name\n",
    prompt: "  保留开头和结尾\n",
    autoPrompt: "\n保留空行  ",
  });

  assert.deepEqual(snapshot, {
    baseUrl: "https://example.com/v1/chat/completions",
    apiKey: "sk-test",
    model: "model-name",
    prompt: "  保留开头和结尾\n",
    autoPrompt: "\n保留空行  ",
  });
});

test("缺失的输入按空字符串处理，不会被写成 undefined", () => {
  assert.deepEqual(llmConfigFromInputValues(), {
    baseUrl: "",
    apiKey: "",
    model: "",
    prompt: "",
    autoPrompt: "",
  });
});

test("所有设置字段都参与快照比较，包括提示词", () => {
  const config = llmConfigFromInputValues({
    baseUrl: "https://example.com/chat",
    apiKey: "key",
    model: "model",
    prompt: "translate {text}",
    autoPrompt: "auto",
  });
  assert.equal(sameLlmConfig(config, { ...config }), true);
  assert.equal(sameLlmConfig(config, { ...config, baseUrl: "https://other.example/chat" }), false);
  assert.equal(sameLlmConfig(config, { ...config, prompt: "changed" }), false);
  assert.equal(sameLlmConfig(config, { ...config, apiKey: "new-key" }), false);
  assert.equal(sameLlmConfig(config, null), false);
});

test("成功结果返回 success 状态和后端的具体文案", () => {
  assert.deepEqual(formatLlmCheckResult({ ok: true, message: "连接成功" }), {
    tone: "success",
    text: "连接成功",
  });
});

test("失败结果返回 error 状态并保留超时、连接和 HTTP 原因", () => {
  for (const message of [
    "请求超时：30 秒内未收到完整响应",
    "连接失败：拒绝连接",
    "HTTP 401 Unauthorized：invalid api key",
  ]) {
    assert.deepEqual(formatLlmCheckResult({ ok: false, message }), {
      tone: "error",
      text: message,
    });
  }
  assert.equal(formatLlmCheckResult({ ok: false }).text, "未提供失败原因");
  assert.equal(formatLlmCheckResult(null).tone, "error");
});

test("调用异常和保存异常都转成可读原因", () => {
  assert.equal(readableLlmCheckError(" 连接被拒绝 "), "连接被拒绝");
  assert.equal(readableLlmCheckError(new Error("保存失败")), "保存失败");
  assert.equal(readableLlmCheckError({ message: "命令不可用" }), "命令不可用");
  assert.equal(readableLlmCheckError("   ", "检验失败"), "检验失败");
  assert.equal(readableLlmCheckError(null), "未知错误");
});
