// 输入框（源 `dui-input` 去 lit 化 React 重写）。
// 语义原样：hover 高亮边框、disabled 态、外部 value 变更回显（受控时跟随 prop），
// 事件以 `{ value }` 载荷经 onInput/onChange 透出（对标源 CustomEvent detail）。
// IME（中文输入法组合）：组合期间只更新本地显示值，不向父级透出，外部 value 同步
// 推迟到组合结束；组合结束时一次性透出最终值。否则每敲一键就把拼音预览传给父级
// 并在 effect 里回写 DOM，程序化改写 value 会结束 IME 组合（拼音被逐字上屏）。

import { useEffect, useRef, useState } from "react";
import type { CSSProperties, FocusEvent } from "react";

export interface InputProps {
  placeholder?: string;
  value?: string;
  defaultValue?: string;
  type?: "text" | "password";
  disabled?: boolean;
  required?: boolean;
  className?: string;
  style?: CSSProperties;
  onInput?: (detail: { value: string }) => void;
  onChange?: (detail: { value: string }) => void;
  onFocus?: () => void;
  onBlur?: () => void;
}

export function Input({
  placeholder = "",
  value,
  defaultValue = "",
  type = "text",
  disabled = false,
  required = false,
  className = "",
  style,
  onInput,
  onChange,
  onFocus,
  onBlur,
}: InputProps) {
  const [inner, setInner] = useState(value ?? defaultValue);
  const composingRef = useRef(false);
  // 组合期间到达的外部 value（null = 无待处理变更）；组合结束时与最终文本冲突则外部优先。
  const pendingExternalRef = useRef<string | null>(null);
  // 组合结束一次性透出的最终值：其后的尾随 input/change 事件（同值）逐通道各吞一次，
  // 防止父级被重复通知（Safari 等浏览器尾随事件时序各异，无尾随事件时由下一次真实输入自然失效）。
  const flushedValueRef = useRef<string | null>(null);
  const suppressInputRef = useRef(false);
  const suppressChangeRef = useRef(false);

  // 源 willUpdate 每次同步 value → _value：受控 prop 变更后输入框正确回显。
  // IME 组合期间禁止回写（会改写 DOM value 结束组合），先存待处理，组合结束后再对齐。
  useEffect(() => {
    if (value === undefined) return;
    if (composingRef.current) {
      pendingExternalRef.current = value;
      return;
    }
    setInner(value);
  }, [value]);

  /** 组合结束：一次性把最终文本透出父级（父级变换如转小写/去非数字此时再经 prop 回同步）。 */
  function finishComposition(finalValue: string) {
    if (!composingRef.current) return;
    composingRef.current = false;
    flushedValueRef.current = finalValue;
    suppressInputRef.current = true;
    suppressChangeRef.current = true;
    const pending = pendingExternalRef.current;
    pendingExternalRef.current = null;
    if (pending !== null && pending !== finalValue) {
      // 组合期间外部值已变更（如表单重置/异步回填）且与最终文本冲突，外部优先，不透出组合文本。
      setInner(pending);
      return;
    }
    setInner(finalValue);
    onInput?.({ value: finalValue });
    onChange?.({ value: finalValue });
  }

  /** 消费一次尾随事件去重标记：值与刚透出的最终值相同才吞掉，异值照常透出。 */
  function consumeSuppression(flag: { current: boolean }, v: string): boolean {
    if (!flag.current) return false;
    flag.current = false;
    return flushedValueRef.current === v;
  }

  return (
    <div
      className={`dui-input-wrapper${disabled ? " dui-input-wrapper--disabled" : ""}${className ? ` ${className}` : ""}`}
      style={style}
    >
      <input
        autoComplete="new-password"
        className="dui-input"
        type={type}
        placeholder={placeholder}
        value={inner}
        disabled={disabled}
        required={required}
        onInput={(e) => {
          const v = e.currentTarget.value;
          const composing = composingRef.current || (e.nativeEvent as InputEvent).isComposing;
          // 组合期间受控模式也要更新 inner，使 React 渲染值与组合文本一致，避免父级重渲染时
          // 用旧 inner 改写 DOM 结束组合；非组合期受控值仍由父级 prop 经 effect 同步。
          if (value === undefined || composing) setInner(v);
          if (composing) return;
          if (consumeSuppression(suppressInputRef, v)) return;
          onInput?.({ value: v });
        }}
        onChange={(e) => {
          const v = e.currentTarget.value;
          const composing = composingRef.current || (e.nativeEvent as InputEvent).isComposing;
          if (value === undefined || composing) setInner(v);
          if (composing) return;
          if (consumeSuppression(suppressChangeRef, v)) return;
          onChange?.({ value: v });
        }}
        onCompositionStart={() => {
          composingRef.current = true;
          pendingExternalRef.current = null;
        }}
        onCompositionEnd={(e) => finishComposition(e.currentTarget.value)}
        onFocus={(_e: FocusEvent<HTMLInputElement>) => onFocus?.()}
        onBlur={(e: FocusEvent<HTMLInputElement>) => {
          // 兜底：失焦时组合却未正常结束（个别输入法/浏览器），先透出最终值再走 blur。
          if (composingRef.current) finishComposition(e.currentTarget.value);
          onBlur?.();
        }}
      />
    </div>
  );
}
