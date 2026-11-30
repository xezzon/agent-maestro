import { describe, expect, it } from "vitest";
import { formatErrorSummary } from "./errorSummary.js";

/**
 * 错误摘要：降级态里给用户看的那一段。
 *
 * 约束是「降级态自身不能再抛错」——抛出的值可能是任何东西（字符串、
 * undefined、对象、循环引用），格式化一旦抛错就会把降级态变成第二次崩溃。
 */
describe("错误摘要", () => {
  it("Error 只取 name 与 message，不带 stack", () => {
    const error = new TypeError("config.variables is undefined");

    const summary = formatErrorSummary(error);

    expect(summary).toBe("TypeError: config.variables is undefined");
    expect(summary).not.toContain(error.stack);
  });

  it("字符串原样展示", () => {
    expect(formatErrorSummary("boom")).toBe("boom");
  });

  it("undefined 与 null 各自展示，不抛错", () => {
    expect(formatErrorSummary(undefined)).toBe("undefined");
    expect(formatErrorSummary(null)).toBe("null");
  });

  it("普通对象按 JSON 展示", () => {
    expect(formatErrorSummary({ code: 42 })).toBe('{"code":42}');
  });

  it("同名同 message 的非 Error 对象按 name: message 展示", () => {
    expect(formatErrorSummary({ name: "WeirdError", message: "坏了" })).toBe(
      "WeirdError: 坏了",
    );
  });

  it("空 message 只展示 name", () => {
    expect(formatErrorSummary(new TypeError(""))).toBe("TypeError");
  });

  it("空字符串展示为未知错误", () => {
    expect(formatErrorSummary("")).toBe("未知错误");
  });

  it("循环引用不抛错", () => {
    const cyclic = { name: "loop" };
    cyclic.self = cyclic;

    expect(() => formatErrorSummary(cyclic)).not.toThrow();
    expect(formatErrorSummary(cyclic)).toContain("loop");
  });

  it("连字符串化与 toString 都失败的对象也不抛错", () => {
    const hostile = {
      get boom() {
        throw new Error("nope");
      },
      toString() {
        throw new Error("nope");
      },
    };

    expect(() => formatErrorSummary(hostile)).not.toThrow();
    expect(formatErrorSummary(hostile)).toBe("未知错误");
  });

  it("读属性就抛的对象也不抛错", () => {
    const hostile = {
      get name() {
        throw new Error("nope");
      },
    };

    expect(() => formatErrorSummary(hostile)).not.toThrow();
  });

  it("不可序列化的值不抛错", () => {
    expect(() => formatErrorSummary(1n)).not.toThrow();
    expect(() => formatErrorSummary(Symbol("s"))).not.toThrow();
  });
});
