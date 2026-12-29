import { X } from "lucide-react";
import type { ReactNode } from "react";

export function DialogHeader({ title, description, onClose, disabled = false, icon }: {
  title: string;
  description?: string;
  onClose: () => void;
  disabled?: boolean;
  /** 标题左侧的语义徽章（如琥珀警告），让状态入口 → 对话框有颜色线索可循 */
  icon?: ReactNode;
}) {
  return (
    <header className="dialog-header">
      {icon && <span className="mt-0.5 shrink-0">{icon}</span>}
      <div className="min-w-0 flex-1">
        <h2 className="text-base font-semibold leading-6 text-[var(--text-primary)]">{title}</h2>
        {description && <p className="mt-1 break-words text-[length:calc(13px*var(--ui-font-scale,1))] leading-5 text-[var(--text-muted)]">{description}</p>}
      </div>
      <button type="button" onClick={onClose} disabled={disabled} aria-label={`关闭${title}`} title="关闭（Esc）"
        className="icon-button -mr-1.5 -mt-1 h-8 w-8 shrink-0 disabled:opacity-50">
        <X size={16} strokeWidth={1.8} aria-hidden="true" />
      </button>
    </header>
  );
}
