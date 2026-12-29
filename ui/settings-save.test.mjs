import test from "node:test";
import assert from "node:assert/strict";
import { createSettingsSaver } from "./settings-save.mjs";

test("失焦和检验合并保存，后续编辑按快照顺序写入", async () => {
  const writes = [];
  let finishFirst;
  const firstWrite = new Promise(resolve => { finishFirst = resolve; });
  const save = createSettingsSaver(async snapshot => {
    writes.push(snapshot);
    if (writes.length === 1) await firstWrite;
    return snapshot;
  });
  const settings = { llmConfig: { model: "first" }, pinOnTop: false };
  const blur = save(settings);
  const check = save(settings);
  assert.equal(check, blur);
  settings.llmConfig.model = "second";
  const edit = save(settings);
  settings.pinOnTop = true;
  const pin = save(settings);
  await new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(writes, [{ llmConfig: { model: "first" }, pinOnTop: false }]);
  finishFirst();
  await Promise.all([blur, check, edit, pin]);
  await save(settings);
  assert.deepEqual(writes.slice(1), [
    { llmConfig: { model: "second" }, pinOnTop: false },
    { llmConfig: { model: "second" }, pinOnTop: true },
  ]);
});

test("保存失败可重试，已排队的新设置仍会落盘", async () => {
  const writes = [];
  const save = createSettingsSaver(async settings => {
    writes.push(settings.model);
    if (settings.model === "first") throw new Error("写入失败");
  });
  await assert.rejects(save({ model: "first" }), /写入失败/);
  const retry = save({ model: "first" });
  const edit = save({ model: "second" });
  await assert.rejects(retry, /写入失败/);
  await edit;
  await save({ model: "second" });
  assert.deepEqual(writes, ["first", "first", "second"]);
});
