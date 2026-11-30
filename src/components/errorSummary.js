/**
 * 错误摘要：页面降级态里展示给用户的那一小段文字。
 *
 * 降级态自身不能再抛错——抛出的值可能是任何东西（字符串、`undefined`、
 * 对象、循环引用），格式化一旦抛错，降级态就变成第二次崩溃。故这里对每个
 * 环节都兜底，最差也只返回一句「未知错误」。
 *
 * 与 `src/main.jsx` 的 `formatReason` 是两回事：那里给日志留全栈（定位要
 * 靠它），这里给用户看一行摘要（stack 留在日志里）。
 */

/** 兜底的兜底：连名字与字符串化都失败时的最后一句。 */
const UNKNOWN_ERROR = "未知错误";

/**
 * 错误摘要：Error 取 `name: message`，其余按抛出值的形态就近展示。
 *
 * 不展示 stack——stack 已在日志文件里（ADR 0008），几十行 React 内部栈会把
 * 「重试」按钮挤出屏幕。
 * @param {unknown} error 被抛出的值
 * @returns {string} 一行摘要，永不抛错
 */
export function formatErrorSummary(error) {
  try {
    const summary = summarize(error);
    return summary === "" ? UNKNOWN_ERROR : summary;
  } catch {
    // 字符串化可能抛（getter 抛错、循环引用等）。
    return UNKNOWN_ERROR;
  }
}

/**
 * 摘要的具体规则；任何异常由 {@link formatErrorSummary} 兜住。
 * @param {unknown} error 被抛出的值
 * @returns {string}
 */
function summarize(error) {
  if (typeof error === "string") return error;
  if (error === undefined) return "undefined";
  if (error === null) return "null";
  if (error instanceof Error) return describeError(error) ?? "";
  if (typeof error === "object") {
    // 跨 realm 的 Error 不是 `instanceof Error`，按 name/message 兜住。
    const described = describeError(error);
    if (described !== null) return described;
    // 普通对象按 JSON 展示结构；不可序列化的值在这里抛错，由外层兜住。
    const json = JSON.stringify(error);
    if (typeof json === "string") return json;
  }
  return String(error);
}

/**
 * 按 `name` 与 `message` 描述一个错误；两者都没有（或读不出来）时返回 `null`，
 * 交给调用方按别的形态展示。
 * @param {unknown} error
 * @returns {string|null}
 */
function describeError(error) {
  const named = readNonEmptyString(error, "name");
  const messaged = readNonEmptyString(error, "message");
  if (named !== null && messaged !== null) return `${named}: ${messaged}`;
  if (named !== null) return named;
  if (messaged !== null) return messaged;
  return null;
}

/**
 * 取一个可读的非空字符串；属性读取本身可能抛（getter 抛错），空串视作没有。
 * @param {unknown} value
 * @param {string} key
 * @returns {string|null}
 */
function readNonEmptyString(value, key) {
  try {
    const raw = value[key];
    return typeof raw === "string" && raw !== "" ? raw : null;
  } catch {
    return null;
  }
}
