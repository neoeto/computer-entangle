# Computer Entangle — Cloudflare Workers Signaling & Encrypted Relay Server

基于 **Cloudflare Workers + Durable Objects（WebSocket Hibernation API）** 构建的公网信令与加密中继服务器。

## 架构特点

- **`DevicePresenceDO`（按 `DeviceId` 水平分片）**：每台在线电脑独立对应一个 Durable Object，空闲挂起时进入 Cloudflare WebSocket Hibernation 休眠状态，**不产生持续计费**。
- **`RelayRoomDO`（按会话 `session_id` 独立实例）**：当 P2P UDP 打洞受阻（双对称 NAT、企业封禁 UDP 防火墙）时，双方通过 443 端口 WSS 转发**端到端 QUIC (TLS 1.3) 密文包**，中继节点无法解密任何画面、音频、按键或文件。
- **内置 Web 免安装主控端托管（Cloudflare Workers Assets）**：通过 `wrangler.jsonc` 的 `assets` 绑定同域托管 `web-client/dist`，部署后直接用浏览器打开 Worker 域名即可输入设备码与连接码发起端到端加密远程控制（ECDH P-256 + Ed25519 验真 + AES-256-GCM + WebCodecs H.264 硬件解码）。
- **可选私有鉴权**：通过 `wrangler secret put SIGNALING_TOKEN` 即可把该 Worker 锁定为仅限自己或团队使用。

## 快速部署到 Cloudflare

```bash
# 1. 先安装 Web 主控端依赖（只需执行一次）
cd web-client && npm install && cd ..

# 2. 部署信令/中继 Worker 与同域 Web 主控端
cd server/cloudflare-signaling
npm install

# （推荐）设置私有访问令牌，防止他人使用你的信令/中继服务
npx wrangler secret put SIGNALING_TOKEN
npx wrangler secret put RELAY_HMAC_SECRET

# 一键构建 Web 主控端并部署到 Cloudflare 全球边缘网络
npm run deploy
```

部署成功后：
1. 将 Cloudflare 返回的域名（例如 `https://computer-entangle-signaling.<your-subdomain>.workers.dev`）和 `SIGNALING_TOKEN` 填入桌面端「设置与安全 → 公网远程控制」并启用；
2. 任意电脑或 iPad 浏览器直接访问同一域名，输入目标设备码与 6 位连接码（或固定密码）即可免安装远程控制。

## 本地开发与测试

```bash
pnpm run typecheck
pnpm test
pnpm run dev   # 启动本地 http://127.0.0.1:8787 调试服务
```
