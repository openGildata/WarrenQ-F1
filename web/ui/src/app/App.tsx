// App：只做路由和壳层装配，不放业务、不放页面。
// 路由表见 `./router.tsx`（`AppRoutes`），壳见 `pages/home/HomeLayout.tsx`。
// 顶部公共头部 `features/shell/AppHeader` 在此装配：home / personal 共用（用户 icon → `#/personal`），
// 登录页浏览器模式无头部（`#/login` 全屏独立）；Tauri 无边框下登录页用极简标题栏（拖拽+窗口控制）。
// 在此处理登录失效。对话中先提示重新登录，确认后退出。
// 登录成功一律落 `#/home`（不记来源页，见 features/auth/RequireAuth#goAfterLogin）。
// 初始补同步（会话级）：同标签页 F5 后用 sessionStorage token 恢复 server 内存，新开无 token 由 RequireAuth 拦。
import { useEffect, useLayoutEffect, useState } from "react";
import { HashRouter, useLocation } from "react-router";
import { AppRoutes } from "./router";
import { AppHeader } from "../features/shell/AppHeader";
import { ArtifactPanel } from "../features/artifacts/ArtifactPanel";
import { isDesktopShell, WindowControls } from "../features/shell/WindowControls";
import { getExplicitToken, setExplicitToken, setUnauthorizedHandler, subscribeExplicitToken } from "../shared/lib/io";
import { setMainWindowMode } from "../shared/lib/tauriBridge";
import { Modal } from "../shared/ui-kit/Modal";
import { clearGildataSession, clearStoredLoginProfile, ensureGildataSessionSynced } from "../entities/gildata/api";
import { logoutAndGoLogin } from "../features/auth/logout";
import { useWebStore } from "./store";

/** 首屏验活失败或其他页面的 401 直接返回登录页。 */
function redirectExpiredLogin(): void {
  setExplicitToken(null);
  try {
    clearStoredLoginProfile();
  } catch {
    // ignore
  }
  void clearGildataSession().catch(() => undefined);
  if (window.location.hash !== "#/login") window.location.hash = "#/login";
}

/** 登录路由无壳全屏；其余路由共用顶部公共头部。 */
function AppShell({ showExpiry }: { showExpiry: boolean }) {
  const location = useLocation();
  const [signingOut, setSigningOut] = useState(false);
  // `#/test-login` 是 `/login` 的兼容重定向，同属登录态。
  // 浏览器模式：登录页无壳全屏；桌面外壳（Tauri 无边框）模式：登录页也需要极简标题栏
  //（可拖拽 + 最小化/关闭），否则窗口无法移动也关不掉。
  const bare =
    location.pathname.startsWith("/login") || location.pathname.startsWith("/test-login");
  useLayoutEffect(() => {
    if (bare) setMainWindowMode("login");
  }, [bare]);

  if (bare) {
    if (!isDesktopShell()) return <AppRoutes />;
    const drag = { "data-tauri-drag-region": "" } as const;
    return (
      <div className="app-root app-root--desktop-login">
        <header className="app-header app-header--minimal" aria-label="窗口标题栏" {...drag}>
          <span className="app-header__spacer" {...drag} />
          <WindowControls canMaximize={false} />
        </header>
        <div className="app-body">
          <AppRoutes />
        </div>
      </div>
    );
  }

  return (
    <>
      <div className="app-root" ref={(node) => { if (node) node.inert = showExpiry; }}>
        <AppHeader />
        <div className="app-body">
          <AppRoutes />
          <ArtifactPanel />
        </div>
      </div>
      {showExpiry ? (
        <Modal
          open
          title="登录失效"
          showCloseButton={false}
          footer={
            <button
              type="button"
              className="modal-btn modal-btn--primary"
              autoFocus
              disabled={signingOut}
              onClick={() => {
                setSigningOut(true);
                void logoutAndGoLogin();
              }}
            >
              确认
            </button>
          }
        >
          <p className="modal-message-text">您的帐号已在其他设备登录,或者登录已过期,需重新登录</p>
        </Modal>
      ) : null}
    </>
  );
}

export default function App() {
  const [showExpiry, setShowExpiry] = useState(false);

  useEffect(() => {
    let awaitingConfirmation = false;
    setUnauthorizedHandler(() => {
      const hash = window.location.hash;
      if (awaitingConfirmation || hash.startsWith("#/login") || hash.startsWith("#/test-login")) return;
      if (getExplicitToken() && /^#\/home\/chat\/?(?:[?#]|$)/i.test(hash) && useWebStore.getState().activeThreadId) {
        awaitingConfirmation = true;
        setShowExpiry(true);
      } else {
        redirectExpiredLogin();
      }
    });
    const unsubscribe = subscribeExplicitToken(() => {
      awaitingConfirmation = false;
      setShowExpiry(false);
    });
    // 初始补同步（会话级）：同标签页 F5 后有 token 才补（新开无 token 由 RequireAuth 同步拦）。
    // 技能广场验活可用则补写 server 内存（server 重启即丢需补），失败回 false 即清三件套跳登录。
    try {
      if (getExplicitToken()) {
        void ensureGildataSessionSynced()
          .then((ok) => {
            if (!ok && !awaitingConfirmation && !window.location.hash.startsWith("#/login")) redirectExpiredLogin();
          })
          .catch(() => undefined);
      }
    } catch {
      // ignore
    }
    return () => {
      setUnauthorizedHandler(null);
      unsubscribe();
    };
  }, []);

  return (
    <HashRouter>
      <AppShell showExpiry={showExpiry} />
    </HashRouter>
  );
}
