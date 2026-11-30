import { isUsablePlugin } from "@/api/plugins";

/**
 * 侧边栏的导航派生：从插件列表推出菜单项与当前插件；从导航 key 推出当前页。
 *
 * 这些派生此前内联在 `App.jsx` 里，零测试——「导航里有、插件页里没有」这类
 * 漂移只能靠人眼看出。派生是纯函数，单独成模块即可直接测。
 */

/** 插件配置页的导航 key 前缀，key 为 `plugin:<id>`（id 是插件唯一标识）。 */
export const PLUGIN_KEY_PREFIX = "plugin:";

/**
 * 页面种类：内容区渲染哪一页。
 *
 * 固定页面的种类与它的导航 key 同名；插件配置页的导航 key 含插件 id
 * （`plugin:<id>`），种类另起一个词。
 */
export const PAGE_PROVIDERS = "providers";
export const PAGE_PLUGINS = "plugins";
export const PAGE_PREFERENCES = "preferences";
export const PAGE_PLUGIN_CONFIG = "plugin-config";

/**
 * 固定页面：不依赖插件列表的那些。菜单文案与降级态的页头标题同源，两处不会
 * 漂移（用户看到的标题与侧边栏对得上）。
 */
export const PROVIDERS_PAGE = { key: PAGE_PROVIDERS, label: "Provider" };
export const PLUGINS_PAGE = { key: PAGE_PLUGINS, label: "Plugins" };
export const PREFERENCES_PAGE = { key: PAGE_PREFERENCES, label: "偏好" };

/** 固定页面的全体（供「每个导航 key 都能解析出页面」这类断言遍历）。 */
export const FIXED_PAGES = [PROVIDERS_PAGE, PLUGINS_PAGE, PREFERENCES_PAGE];

/** 侧边栏结构：品牌置顶，普通菜单居中，功能性入口置底（见 issue #34）。 */
export const NAV_MAIN_ITEMS = [PROVIDERS_PAGE];
export const NAV_BOTTOM_ITEMS = [PLUGINS_PAGE, PREFERENCES_PAGE];

/**
 * 插件的导航项：每个已启用且加载成功的插件各占一个菜单项，直达其插件配置页；
 * 已禁用或加载失败的插件不出现（ticket #91）。
 * @param {import("@/api/plugins").PluginView[]} plugins
 * @returns {{ key: string, label: string }[]}
 */
export function pluginNavItems(plugins) {
  return plugins.filter(isUsablePlugin).map((plugin) => ({
    key: `${PLUGIN_KEY_PREFIX}${plugin.id}`,
    label: plugin.id,
  }));
}

/**
 * 当前导航 key 指向的插件；不是插件配置页（或是已不在列表里的插件）时返回
 * `null`——界面据此不渲染插件配置页。
 * @param {import("@/api/plugins").PluginView[]} plugins
 * @param {string} current 当前导航 key
 * @returns {import("@/api/plugins").PluginView|null}
 */
export function currentPluginOf(plugins, current) {
  if (!current.startsWith(PLUGIN_KEY_PREFIX)) return null;
  // 前缀之后是插件 id（`PluginView.id`），不是 `source`（`builtin:<id>`）。
  const id = current.slice(PLUGIN_KEY_PREFIX.length);
  return plugins.find((plugin) => plugin.id === id) ?? null;
}

/**
 * @typedef {Object} PageRoute
 * @property {string} pageId 页面标识（导航 key）：错误边界以它为 key，页面
 *   切换即重建，错误态不跨页。
 * @property {string} title 页面标题：降级态的页头用，与侧边栏的菜单文案一致。
 * @property {string} kind 页面种类（`PAGE_*`），内容区据此渲染哪一页。
 * @property {import("@/api/plugins").PluginView=} plugin 插件配置页对应的插件。
 */

/**
 * 当前导航 key 指向哪一页。
 *
 * 内容区是所有页面的唯一入口（`src/pages/PageOutlet.jsx`），页面的解析放在
 * 这里：纯函数、可直接测，新增页面时「哪个 key 渲染哪一页」看这一处即可。
 * @param {string} current 当前导航 key
 * @param {import("@/api/plugins").PluginView[]} plugins 插件列表
 * @returns {PageRoute|null} 解析不出页面时返回 `null`（内容区留空）
 */
export function resolvePage(current, plugins) {
  const plugin = currentPluginOf(plugins, current);
  if (plugin !== null) {
    // 标题与插件配置页自己的页头一致（插件 id 缺失时退回来源）。
    return {
      pageId: current,
      title: plugin.id || plugin.source,
      kind: PAGE_PLUGIN_CONFIG,
      plugin,
    };
  }
  const fixed = FIXED_PAGES.find((page) => page.key === current);
  if (fixed === undefined) return null;
  return { pageId: fixed.key, title: fixed.label, kind: fixed.key };
}
