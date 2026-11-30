import { describe, expect, it, vi } from "vitest";
import {
  FIXED_PAGES,
  NAV_BOTTOM_ITEMS,
  NAV_MAIN_ITEMS,
  PAGE_PLUGIN_CONFIG,
  currentPluginOf,
  pluginNavItems,
  resolvePage,
} from "./navigation.js";

// Tauri IPC 是系统边界：读取路径只能通过打桩 `invoke` 观察。
vi.mock("@tauri-apps/api/core", () => ({ invoke: vi.fn() }));

/**
 * 构造一个插件视图（界面形态）：未显式给出的字段取空形态。
 * @param {Partial<import("@/api/plugins").PluginView>} overrides
 */
function makePlugin(overrides = {}) {
  return {
    source: "builtin:pi",
    builtin: true,
    enabled: true,
    id: "pi",
    ...overrides,
  };
}

describe("侧边栏的导航派生", () => {
  it("只有可用插件（已启用且加载成功）占导航项", () => {
    const items = pluginNavItems([
      makePlugin(),
      makePlugin({ id: "off", enabled: false }),
      makePlugin({ id: "bad", error: "配置已损坏" }),
    ]);

    expect(items).toStrictEqual([{ key: "plugin:pi", label: "pi" }]);
  });

  it("没有可用插件时没有导航项", () => {
    expect(pluginNavItems([])).toStrictEqual([]);
    expect(
      pluginNavItems([makePlugin({ enabled: false })]),
      "禁用插件不进导航",
    ).toStrictEqual([]);
  });

  it("当前导航 key 指向插件时取到该插件", () => {
    const plugins = [
      makePlugin(),
      makePlugin({ id: "zed", source: "builtin:zed" }),
    ];

    expect(currentPluginOf(plugins, "plugin:zed")).toStrictEqual(plugins[1]);
    expect(currentPluginOf(plugins, "plugin:pi")).toStrictEqual(plugins[0]);
  });

  it("不是插件配置页、或插件已不在列表里时没有当前插件", () => {
    const plugins = [makePlugin()];

    expect(currentPluginOf(plugins, "providers")).toBeNull();
    expect(currentPluginOf(plugins, "plugins")).toBeNull();
    expect(currentPluginOf(plugins, "plugin:gone")).toBeNull();
    expect(currentPluginOf([], "plugin:pi")).toBeNull();
  });
});

/**
 * 当前页的解析：内容区的唯一入口据此决定渲染哪一页（issue #103）。
 */
describe("当前页的解析", () => {
  it("固定页面各自解析出对应的页", () => {
    expect(resolvePage("providers", [])).toStrictEqual({
      pageId: "providers",
      title: "Provider",
      kind: "providers",
    });
    expect(resolvePage("plugins", [])).toStrictEqual({
      pageId: "plugins",
      title: "Plugins",
      kind: "plugins",
    });
    expect(resolvePage("preferences", [])).toStrictEqual({
      pageId: "preferences",
      title: "偏好",
      kind: "preferences",
    });
  });

  it("插件配置页的标识含插件 id，标题取插件 id", () => {
    const plugins = [
      makePlugin(),
      makePlugin({ id: "zed", source: "builtin:zed" }),
    ];

    const route = resolvePage("plugin:zed", plugins);

    expect(route.kind).toBe(PAGE_PLUGIN_CONFIG);
    expect(route.pageId).toBe("plugin:zed");
    expect(route.title).toBe("zed");
    expect(route.plugin).toBe(plugins[1]);
  });

  it("插件 id 缺失时标题退回来源", () => {
    const plugins = [makePlugin({ id: "", source: "https://x/plugin" })];

    const route = resolvePage("plugin:", plugins);

    expect(route.kind).toBe(PAGE_PLUGIN_CONFIG);
    expect(route.title).toBe("https://x/plugin");
  });

  it("未知 key 解析不出页面", () => {
    expect(resolvePage("nope", [])).toBeNull();
    expect(resolvePage("plugin:gone", [])).toBeNull();
    expect(resolvePage("", [])).toBeNull();
  });

  it("侧边栏的每个导航 key 都能解析出页面", () => {
    const plugins = [makePlugin()];
    const keys = [
      ...NAV_MAIN_ITEMS,
      ...NAV_BOTTOM_ITEMS,
      ...pluginNavItems(plugins),
    ].map((item) => item.key);

    for (const key of keys) {
      expect(resolvePage(key, plugins), key).not.toBeNull();
    }
  });

  it("固定页面的键与种类一一对应", () => {
    for (const page of FIXED_PAGES) {
      expect(resolvePage(page.key, []).kind).toBe(page.key);
    }
  });
});
