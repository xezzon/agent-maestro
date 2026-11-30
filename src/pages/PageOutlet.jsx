import PageErrorBoundary from "@/components/PageErrorBoundary";
import {
  PAGE_PLUGIN_CONFIG,
  PAGE_PLUGINS,
  PAGE_PREFERENCES,
  PAGE_PROVIDERS,
  resolvePage,
} from "@/navigation";
import PluginsPage from "./plugins";
import PluginConfigPage from "./plugin-config";
import PreferencesPage from "./preferences";
import ProvidersPage from "./provider";

/**
 * 内容区的唯一入口：所有页面都从这里进入，且都被页面级错误边界包着。
 *
 * 为什么是单一入口：某一页渲染失败时，React 默认会卸载整棵组件树，整个应用
 * 白屏（issue #103）。页面都从这里进，边界就只需要一处——新增页面只要接在
 * 这里就自动获得「单页失败不影响其它页」的保护；要审查「哪些页面被保护」，
 * 看这一处即可。
 *
 * 边界以页面标识（导航 key）为 key：切页即重建，错误态不跨页——从崩溃页切走
 * 再切回看到的是正常页面。
 * @param {Object} param0
 * @param {string} param0.current 当前导航 key
 * @param {import("@/api/plugins").PluginView[]} param0.plugins 插件列表
 * @param {boolean} param0.pluginsLoading 插件列表加载中
 * @param {string=} param0.pluginsError 插件列表加载失败的原因
 * @param {() => Promise<import("@/api/plugins").PluginView[] | null>} param0.onReloadPlugins 刷新插件列表
 */
export default function PageOutlet({
  current,
  plugins,
  pluginsLoading,
  pluginsError,
  onReloadPlugins,
}) {
  const route = resolvePage(current, plugins);
  // 解析不出页面（导航 key 不认识，或它指向的插件已从列表里消失）：内容区留空，
  // 与既有行为一致。
  if (route === null) return null;
  return (
    <PageErrorBoundary pageId={route.pageId} pageTitle={route.title}>
      <PageBody
        route={route}
        plugins={plugins}
        pluginsLoading={pluginsLoading}
        pluginsError={pluginsError}
        onReloadPlugins={onReloadPlugins}
      />
    </PageErrorBoundary>
  );
}

/**
 * 按页面种类渲染对应的那一页。
 * @param {Object} param0
 * @param {import("@/navigation").PageRoute} param0.route 当前页
 * @param {import("@/api/plugins").PluginView[]} param0.plugins 插件列表
 * @param {boolean} param0.pluginsLoading 插件列表加载中
 * @param {string=} param0.pluginsError 插件列表加载失败的原因
 * @param {() => Promise<import("@/api/plugins").PluginView[] | null>} param0.onReloadPlugins 刷新插件列表
 */
function PageBody({
  route,
  plugins,
  pluginsLoading,
  pluginsError,
  onReloadPlugins,
}) {
  switch (route.kind) {
    case PAGE_PROVIDERS:
      return <ProvidersPage plugins={plugins} />;
    case PAGE_PLUGINS:
      return (
        <PluginsPage
          plugins={plugins}
          loading={pluginsLoading}
          loadError={pluginsError}
          onReload={onReloadPlugins}
        />
      );
    case PAGE_PREFERENCES:
      return <PreferencesPage />;
    case PAGE_PLUGIN_CONFIG:
      // key 随插件来源变化：换一个插件即整页重建，不留上一个插件的状态。
      return (
        <PluginConfigPage key={route.plugin.source} plugin={route.plugin} />
      );
    default:
      // 种类是闭集（`navigation.js` 的 `PAGE_*`），走不到这里；真走到了说明
      // 解析与渲染两处漂移（新增页面只改了前者）。抛出去——边界会把它收成
      // 降级态，用户看到「这一页坏了」而不是一片空白。
      throw new Error(`未接线的页面种类：${route.kind}`);
  }
}
