import { ErrorBoundary } from "react-error-boundary";
import { Alert, Button, Flex, Typography } from "antd";
import { formatErrorSummary } from "./errorSummary";

/**
 * 页面级错误边界：某一页渲染失败时，只把该页区域换成降级态。
 *
 * 为什么是「页面」粒度：React 默认的未捕获错误处理会卸载整棵组件树，页面
 * 内部的一处渲染缺陷曾让整个应用白屏（issue #103）。边界只包内容区里的当前
 * 页面，侧边栏与其它页面照常可用，切页即恢复。
 *
 * 为什么边界自己不记日志：`src/main.jsx` 的 `createRoot` 传了 `onCaughtError`，
 * 把出错值与组件栈一起 `console.error`，由既有镜像写进日志文件（ADR 0008）。
 * 边界再记一遍只会重复；日志里没有页面标识是已知的取舍——将来若需要，在
 * `componentDidCatch` 补一行即可。
 *
 * 页面标识（`pageId`）随导航 key 变化：key 变了边界就重建，错误态不跨页；
 * 插件配置页的标识含插件 id，切换插件即重建。
 * @param {Object} param0
 * @param {string} param0.pageId 页面标识（导航 key）
 * @param {string} param0.pageTitle 页面标题
 * @param {import("react").ReactNode} param0.children 页面内容
 */
export default function PageErrorBoundary({ pageId, pageTitle, children }) {
  return (
    <ErrorBoundary
      key={pageId}
      fallbackRender={({ error, resetErrorBoundary }) => (
        <PageFallback
          pageId={pageId}
          pageTitle={pageTitle}
          error={error}
          onRetry={resetErrorBoundary}
        />
      )}
    >
      {children}
    </ErrorBoundary>
  );
}

/**
 * 降级态：页头 + 错误告警 + 摘要 + 重试。
 *
 * 文案明确指向「界面缺陷」，与「加载失败」（命令报错）区分：后者重试有意义，
 * 前者多半要反馈。摘要只展示 `name: message`，stack 留在日志里。
 * @param {Object} param0
 * @param {string} param0.pageId 页面标识
 * @param {string} param0.pageTitle 页面标题
 * @param {unknown} param0.error 抛出的值
 * @param {() => void} param0.onRetry 重置边界并重新挂载该页
 */
function PageFallback({ pageId, pageTitle, error, onRetry }) {
  return (
    <div className="page">
      <div className="page-header">
        <Typography.Title level={4} style={{ margin: 0 }}>
          {pageTitle}
        </Typography.Title>
      </div>
      <Alert
        type="error"
        showIcon
        title="此页面渲染失败"
        description={
          <Flex vertical gap={8}>
            <Typography.Text>
              这是界面缺陷，不是数据加载失败。请重试；若仍然失败，请把摘要反馈给维护者。
            </Typography.Text>
            <Typography.Text type="secondary">
              页面标识：{pageId}
            </Typography.Text>
            <pre className="error-detail error-summary">
              {formatErrorSummary(error)}
            </pre>
          </Flex>
        }
        action={<Button onClick={() => onRetry()}>重试</Button>}
      />
    </div>
  );
}
