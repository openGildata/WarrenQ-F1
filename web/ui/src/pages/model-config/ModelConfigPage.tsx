// 模型配置页（React 重写，对标源 `model-config.ts` 核心：6家预设+自定义增删改）。
// 后端 `GET/POST /api/model-providers` + `GET/PUT/DELETE /api/model-providers/{id}`
// （落盘 web-model-providers.json + 写穿 WQCODE_HOME/config.toml [model_providers.*]，wire_api=responses）。
import { useEffect, useState } from "react";
import {
  createModelProvider,
  deleteModelProvider,
  fetchModelProviders,
  updateModelProvider,
} from "../../entities/config/api";
import {
  PRESET_PROVIDERS,
  PROVIDER_DOC_URLS,
  isValidProviderId,
  slugifyProviderId,
  type ModelProvider,
} from "../../entities/config/types";
import { Button, Modal } from "../../shared/ui-kit";
import { openStaticPage } from "../../shared/lib/openStaticPage";
import "./model-config.css";

interface FormState {
  preset: string;
  id: string;
  name: string;
  baseUrl: string;
  model: string;
  apiKey: string;
}

const EMPTY_FORM: FormState = {
  preset: "custom",
  id: "",
  name: "",
  baseUrl: "",
  model: "",
  apiKey: "",
};

/** 仅支持 OpenAI Response 协议（后端 wire_api 卡死 responses，见 model_providers.rs）。 */
const RESPONSE_ONLY_HINT = "仅支持 OpenAI Response 协议模型";

function avatarChar(name: string): string {
  return (name || "?").charAt(0).toUpperCase();
}

export function ModelConfigPage() {
  const [providers, setProviders] = useState<ModelProvider[]>([]);
  const [loading, setLoading] = useState(true);
  const [search, setSearch] = useState("");
  const [modalVisible, setModalVisible] = useState(false);
  const [editingId, setEditingId] = useState<string | null>(null);
  const [form, setForm] = useState<FormState>(EMPTY_FORM);
  const [formError, setFormError] = useState("");
  const [saving, setSaving] = useState(false);
  const [deleteId, setDeleteId] = useState("");
  const [configPath, setConfigPath] = useState("");
  const [toast, setToast] = useState<string | null>(null);

  const load = async (): Promise<void> => {
    setLoading(true);
    try {
      const data = await fetchModelProviders();
      setProviders(data.providers);
      if (data.configPath) setConfigPath(data.configPath);
    } catch (e) {
      setToast(e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  };

  useEffect(() => {
    void load();
  }, []);

  useEffect(() => {
    if (!toast) return;
    const t = window.setTimeout(() => setToast(null), 3200);
    return () => window.clearTimeout(t);
  }, [toast]);

  const filtered = providers.filter((p) => {
    const q = search.trim().toLowerCase();
    if (!q) return true;
    return (
      p.id.toLowerCase().includes(q) ||
      p.name.toLowerCase().includes(q) ||
      p.model.toLowerCase().includes(q)
    );
  });

  const applyPreset = (key: string): void => {
    if (key === "custom") {
      setForm(EMPTY_FORM);
      setFormError("");
      return;
    }
    const p = PRESET_PROVIDERS.find((x) => x.key === key);
    if (!p) return;
    setForm((f) => ({
      ...f,
      preset: key,
      id: p.key,
      name: p.label,
      baseUrl: p.baseUrl,
    }));
  };

  const openAdd = (): void => {
    setEditingId(null);
    setForm(EMPTY_FORM);
    setFormError("");
    setModalVisible(true);
  };

  const openEdit = (p: ModelProvider): void => {
    const presetHit = PRESET_PROVIDERS.find((x) => x.baseUrl === p.baseUrl)?.key ?? "custom";
    setEditingId(p.id);
    setForm({
      preset: presetHit,
      id: p.id,
      name: p.name,
      baseUrl: p.baseUrl,
      model: p.model,
      apiKey: "",
    });
    setFormError("");
    setModalVisible(true);
  };

  const validate = (): string | null => {
    if (!editingId) {
      // id 为空按名称自动生成（与后端 slugify 对齐），大写自动转小写后再校验，不再卡死。
      const raw = form.id.trim().toLowerCase();
      const effectiveId = raw || slugifyProviderId(form.name);
      if (!isValidProviderId(effectiveId)) return "id 须匹配 ^[a-z0-9][a-z0-9-_]{0,63}$（小写字母/数字开头）";
    }
    if (!form.name.trim()) return "名称必填";
    const url = form.baseUrl.trim();
    if (!(url.startsWith("http://") || url.startsWith("https://"))) {
      return "baseUrl 须以 http:// 或 https:// 开头（仅 OpenAI Response 协议兼容端点可用）";
    }
    if (!form.model.trim()) return "model 必填（如 deepseek-chat；打开对话时用 provider/model）";
    if (/\s/.test(form.model.trim())) return "model 不能含空格";
    // apiKey 全放开：所有 provider 均不校验格式/类型，随用户输入；自定义/Ollama 可留空。
    return null;
  };

  const save = async (): Promise<void> => {
    const err = validate();
    if (err) {
      setFormError(err);
      return;
    }
    setSaving(true);
    setFormError("");
    try {
      if (editingId) {
        const body: Record<string, string> = {
          name: form.name.trim(),
          baseUrl: form.baseUrl.trim(),
          model: form.model.trim(),
        };
        // 编辑页 apiKey 留空=不改；只有填写才轮换/清空需显式逻辑：此处填写即更新，不填不传。
        if (form.apiKey.trim()) body.apiKey = form.apiKey.trim();
        await updateModelProvider(editingId, body);
        setToast("已保存（需重启 app-server 生效）");
      } else {
        // id 为空按名称自动生成，大写转小写；apiKey 原样保存不校验格式，自定义/Ollama 可留空。
        const rawId = form.id.trim().toLowerCase();
        const effectiveId = rawId || slugifyProviderId(form.name);
        await createModelProvider({
          id: effectiveId,
          name: form.name.trim(),
          baseUrl: form.baseUrl.trim(),
          model: form.model.trim(),
          apiKey: form.apiKey,
        });
        setToast("已新增（需重启 app-server 生效）");
      }
      setModalVisible(false);
      await load();
    } catch (e) {
      setFormError(e instanceof Error ? e.message : String(e));
    } finally {
      setSaving(false);
    }
  };

  const confirmDelete = async (): Promise<void> => {
    if (!deleteId) return;
    try {
      await deleteModelProvider(deleteId);
      setToast("已删除（需重启 app-server 生效）");
      setDeleteId("");
      await load();
    } catch (e) {
      setToast(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div className="model-config">
      <div className="model-config__header">
        <div className="model-config__title-wrap">
          <p className="model-config__title">模型配置</p>
          <span
            className="model-config__help-icon"
            title="配置你的私域模型和模型功能设置"
          >
            <svg viewBox="0 0 24 24" fill="none" width="16" height="16">
              <circle cx="12" cy="12" r="10" stroke="currentColor" strokeWidth="2" />
              <path
                d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"
                stroke="currentColor"
                strokeWidth="2"
                strokeLinecap="round"
                strokeLinejoin="round"
              />
              <circle cx="12" cy="17" r="0.5" fill="currentColor" stroke="currentColor" strokeWidth="1" />
            </svg>
          </span>
          <span className="model-form__subtitle-tag">{RESPONSE_ONLY_HINT}</span>
        </div>
        <Button
          type="primary"
          onClick={openAdd}
          icon={
            <svg viewBox="0 0 24 24" fill="none" width="14" height="14">
              <line x1="12" y1="5" x2="12" y2="19" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
              <line x1="5" y1="12" x2="19" y2="12" stroke="currentColor" strokeWidth="2" strokeLinecap="round" />
            </svg>
          }
        >
          添加模型
        </Button>
      </div>
      <p className="model-form__subtitle">
        自定义 Provider（Responses 兼容端点直配；openai-completions 非兼容端点暂不支持；保存后需重启
        app-server 生效）
      </p>

      <div className="model-config__toolbar">
        <input
          className="model-config__search"
          placeholder="搜索 id / 名称 / model"
          value={search}
          onChange={(e) => setSearch(e.target.value)}
        />
        {configPath && <span className="muted">落盘：{configPath}</span>}
      </div>

      <div className="model-config__content">
        {loading ? (
          <div className="model-config__loading">
            <p className="muted">加载中…</p>
          </div>
        ) : filtered.length === 0 ? (
          <div className="model-config__empty">
            <div className="model-config__empty-icon">
              <svg xmlns="http://www.w3.org/2000/svg" width="96" height="96" viewBox="0 0 128 128" fill="none">
                <path
                  d="M64 114C91.6142 114 114 91.6142 114 64C114 36.3858 91.6142 14 64 14C36.3858 14 14 36.3858 14 64C14 91.6142 36.3858 114 64 114Z"
                  fill="#E6E8EB"
                />
                <path d="M28 52L64 40V84L28 96V52Z" fill="#C5C7C9" />
                <path d="M64 40L100 52V96L64 84V40Z" fill="#C5C7C9" />
              </svg>
            </div>
            <div className="model-config__empty-title">暂无配置的模型</div>
            <p className="model-config__empty-text">
              点击右上「添加模型」，按 OpenAI Response 协议接入（支持 DeepSeek / Qwen 等 6 家预设）。
            </p>
          </div>
        ) : (
          <div className="model-config__card-list">
            {filtered.map((p) => (
              <div className="model-card" key={p.id}>
                <div className="model-card__left">
                  <div className="model-card__avatar">{avatarChar(p.name || p.id)}</div>
                  <div className="model-card__info">
                    <div className="model-card__name-row">
                      <span className="model-card__model-name">
                        {p.model ? `${p.id}/${p.model}` : p.id}
                      </span>
                      <span className="model-card__tag model-card__tag--capability">Response</span>
                    </div>
                    <div className="model-card__meta">
                      <span className="model-card__provider-name">{p.name || p.id}</span>
                      <span className="model-card__base-url"> · {p.baseUrl}</span>
                    </div>
                    <div className="model-card__meta">
                      key：{p.hasApiKey ? p.maskedKey || "****" : "未设置（本地免 key 通道如 Ollama 可留空）"}
                    </div>
                  </div>
                </div>
                <div className="model-card__right">
                  <Button size="small" onClick={() => openEdit(p)}>
                    编辑
                  </Button>
                  <Button size="small" danger onClick={() => setDeleteId(p.id)}>
                    删除
                  </Button>
                </div>
              </div>
            ))}
          </div>
        )}
      </div>

      <Modal
        open={modalVisible}
        mode="info"
        title={editingId ? `编辑模型 ${editingId}` : "添加模型"}
        confirmText={saving ? "保存中…" : "保存"}
        cancelText="取消"
        width="520px"
        confirmDisabled={saving}
        closeOnConfirm={false}
        onConfirm={() => void save()}
        onCancel={() => setModalVisible(false)}
      >
        <div className="model-form">
          <div className="model-form__tag-row">
            <span className="model-form__subtitle-tag">{RESPONSE_ONLY_HINT}</span>
          </div>
          <p className="model-form__subtitle">
            Responses 兼容端点直配；openai-completions 非兼容端点暂不支持
          </p>
          {!editingId && (
            <label>
              预设供应商
              <select value={form.preset} onChange={(e) => applyPreset(e.target.value)}>
                <option value="custom">自定义</option>
                {PRESET_PROVIDERS.map((p) => (
                  <option key={p.key} value={p.key}>
                    {p.label}
                  </option>
                ))}
              </select>
            </label>
          )}
          {!editingId && form.preset !== "custom" && PROVIDER_DOC_URLS[form.preset] && (
            <p className="muted">
              <button
                type="button"
                className="model-form__doc-link"
                onClick={() => openStaticPage(PROVIDER_DOC_URLS[form.preset])}
              >
                查看{form.preset}官方文档
              </button>
              （key 获取与模型名以官方为准）
            </p>
          )}
          {!editingId && (
            <label>
              id（小写 slug，用作 provider 前缀；留空按名称自动生成）
              <input
                value={form.id}
                onChange={(e) => setForm({ ...form, id: e.target.value })}
                placeholder="如 deepseek（留空自动生成，大写自动转小写）"
              />
            </label>
          )}
          <label>
            名称
            <input
              value={form.name}
              onChange={(e) => setForm({ ...form, name: e.target.value })}
              placeholder="如 深度求索"
            />
          </label>
          <label>
            API 基础地址（Response 兼容）
            <input
              value={form.baseUrl}
              onChange={(e) => setForm({ ...form, baseUrl: e.target.value })}
              placeholder="请输入 API 基础地址，如 https://api.deepseek.com"
            />
          </label>
          <label>
            model（静态手填）
            <input
              value={form.model}
              onChange={(e) => setForm({ ...form, model: e.target.value })}
              placeholder="如 deepseek-chat"
            />
          </label>
          <p className="model-form__hint">
            仅支持 OpenAI Response 协议的兼容端点；保存后需重启 app-server 生效。
          </p>
          <label>
            apiKey{editingId ? "（留空=不改；填写即更新，不校验格式）" : "（选填，自定义/Ollama 可留空；填写即原样保存，不校验格式）"}
            <input
              type="password"
              value={form.apiKey}
              onChange={(e) => setForm({ ...form, apiKey: e.target.value })}
              placeholder={editingId ? "留空则保留原 key" : "选填，任意格式原样保存"}
            />
          </label>
          {formError && <p className="model-config__error-inline">{formError}</p>}
        </div>
      </Modal>

      <Modal
        open={!!deleteId}
        mode="confirm"
        title={deleteId ? `删除 ${deleteId}？` : "删除模型？"}
        message={
          deleteId
            ? `本地 JSON 与上游 config.toml [model_providers.${deleteId}] 同删，需重启生效。`
            : "本地 JSON 与上游 config.toml 同删，需重启生效。"
        }
        confirmText="删除"
        cancelText="取消"
        onConfirm={() => void confirmDelete()}
        onCancel={() => setDeleteId("")}
      />

      {toast && <div className="model-config__toast">{toast}</div>}
    </div>
  );
}
