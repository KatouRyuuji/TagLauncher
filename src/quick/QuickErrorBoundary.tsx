import { Component, type ErrorInfo, type ReactNode } from "react";
import * as db from "../lib/db";

interface QuickErrorBoundaryProps {
  children: ReactNode;
}

interface QuickErrorBoundaryState {
  error: Error | null;
  copied: boolean;
}

/**
 * 全局快速窗（搜索 / 钉住视图 / 右键收纳共用 WebView）顶层错误边界：
 * - 不引入 Tailwind 与主窗组件，严格仅用 quick.css 现有类名与主题 CSS 变量，维持常驻低内存预算；
 * - 渲染崩溃时揭开 `data-quick-hidden` 防止透明空窗悬挂，支持按 Esc 或点击按钮立即收起窗口，
 *   或点击「重试恢复」重置错误态 / 重新加载快速面板。
 */
export class QuickErrorBoundary extends Component<QuickErrorBoundaryProps, QuickErrorBoundaryState> {
  state: QuickErrorBoundaryState = { error: null, copied: false };

  static getDerivedStateFromError(error: Error): Partial<QuickErrorBoundaryState> {
    return { error };
  }

  componentDidCatch(error: Error, errorInfo: ErrorInfo) {
    console.error("[QuickErrorBoundary] 快速面板渲染异常:", error, errorInfo.componentStack);
    document.documentElement.removeAttribute("data-quick-hidden");
    window.addEventListener("keydown", this.handleKeyDown);
  }

  componentWillUnmount() {
    window.removeEventListener("keydown", this.handleKeyDown);
  }

  private handleKeyDown = (event: KeyboardEvent) => {
    if (event.key === "Escape" && this.state.error) {
      event.preventDefault();
      this.handleHide();
    }
  };

  private handleHide = () => {
    void Promise.resolve(db.quickHide()).catch(() => {});
  };

  private handleRetry = () => {
    window.removeEventListener("keydown", this.handleKeyDown);
    this.setState({ error: null, copied: false });
  };

  private handleCopy = () => {
    const { error } = this.state;
    if (!error || !navigator.clipboard) return;
    navigator.clipboard
      .writeText(`${error.name}: ${error.message}\n${error.stack ?? ""}`)
      .then(() => {
        this.setState({ copied: true });
        window.setTimeout(() => this.setState({ copied: false }), 1800);
      })
      .catch(() => {});
  };

  render() {
    const { error, copied } = this.state;
    if (!error) return this.props.children;

    return (
      <div
        className="quick-shell"
        role="alertdialog"
        aria-label="快速面板发生异常"
        style={{ justifyContent: "center", alignItems: "center", textAlign: "center" }}
      >
        <div style={{ maxWidth: "360px", width: "100%", padding: "var(--spacing-md)" }}>
          <div style={{ fontWeight: "var(--font-weight-semibold)", marginBottom: "var(--spacing-xs)" }}>
            快速面板遇到了意外错误
          </div>
          <div style={{ color: "var(--text-muted)", fontSize: "var(--font-size-xs)", marginBottom: "var(--spacing-sm)" }}>
            你的库内数据完好无损。可点击重试恢复，或按 Esc 收起窗口。
          </div>
          <div
            style={{
              maxHeight: "72px",
              overflow: "auto",
              padding: "var(--spacing-xs) var(--spacing-sm)",
              borderRadius: "var(--radius-sm)",
              border: "var(--border-width, 1px) solid var(--border-subtle)",
              background: "var(--glass-bg-strong)",
              color: "var(--text-muted)",
              fontSize: "var(--font-size-xs)",
              textAlign: "left",
              wordBreak: "break-all",
              marginBottom: "var(--spacing-md)",
            }}
          >
            {error.name}: {error.message}
          </div>
          <div style={{ display: "flex", justifyContent: "center", gap: "var(--spacing-sm)", flexWrap: "wrap" }}>
            <button
              type="button"
              onClick={this.handleRetry}
              style={{
                padding: "6px 14px",
                borderRadius: "var(--radius-md)",
                border: "none",
                background: "var(--accent-primary)",
                color: "var(--text-invert)",
                cursor: "pointer",
                fontSize: "var(--font-size-sm)",
              }}
            >
              重试恢复
            </button>
            <button
              type="button"
              onClick={this.handleCopy}
              style={{
                padding: "6px 12px",
                borderRadius: "var(--radius-md)",
                border: "var(--border-width, 1px) solid var(--border-subtle)",
                background: "var(--glass-bg-strong)",
                color: "var(--text-primary)",
                cursor: "pointer",
                fontSize: "var(--font-size-sm)",
              }}
            >
              {copied ? "已复制" : "复制详情"}
            </button>
            <button
              type="button"
              onClick={this.handleHide}
              style={{
                padding: "6px 12px",
                borderRadius: "var(--radius-md)",
                border: "var(--border-width, 1px) solid var(--border-subtle)",
                background: "transparent",
                color: "var(--text-muted)",
                cursor: "pointer",
                fontSize: "var(--font-size-sm)",
              }}
            >
              收起（Esc）
            </button>
          </div>
        </div>
      </div>
    );
  }
}
