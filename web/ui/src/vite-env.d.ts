/// <reference types="vite/client" />
/// <reference lib="es2022.array" />

interface ImportMetaEnv {
  /** 同源 /api 兜底；跨域直连调试时填网关地址。构建时按 --mode 注入（见 .env.example）。 */
  readonly VITE_API_BASE?: string;
  /** io 默认超时毫秒，缺省 10000。 */
  readonly VITE_API_TIMEOUT_MS?: string;
  /** 文件资源基址（技能图标等相对路径拼绝对地址），缺省留空。 */
  readonly VITE_ASSET_BASE?: string;
  /**
   * 测试登录页总开关：仅 `.env.test` 置 1（`vite build --mode test`）。
   * 生产构建（`vite build`）不读 `.env.test`，恒为关闭。
   */
  readonly VITE_ENABLE_TEST_LOGIN?: string;
  /** 注册渠道 id（聚源个人中心注册接口），缺省用测试环境渠道号。 */
  readonly VITE_REGISTER_CHANNEL_ID?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
