# HAJIMI-Drop 更新器 Ed25519 密钥轮换与离线签名手册

> 适用版本：`1.0.0` 及以上  
> 代码位置：`crates/hajimi-core/src/updater.rs`、`crates/hajimi-core/examples/release_sign.rs`、`apps/desktop/scripts/sign-release.ps1`

## 1. 当前 1.0.0 默认安全占位说明

`crates/hajimi-core/src/updater.rs` 中默认内置了以下两项**安全占位常量**：

- `DEFAULT_RELEASE_PUBLIC_KEY_B64`：由固定哈希派生的无私钥占位公钥（Nothing-Up-My-Sleeve），确保测试构建绝不会意外信任任何未知第三方签名。
- `DEFAULT_UPDATE_MANIFEST_URL`：`https://updates.hajimi-drop.example/v1/windows-x64.json`（RFC 2606 保留域名，防测试版误连外部真实站点）。

同时，应用启动与托盘常驻阶段**零自动外联**，仅在用户手动点击「检查更新」时才会发起 TLS 1.2+ 请求，并在解析 JSON 前严格校验 Ed25519 签名、防降级版本号与流式 SHA-256。

---

## 2. 首次生产发版前：生成离线 Ed25519 密钥对

请在**离线可信机器**（或受控签名环境）执行：

```powershell
pwsh -NoProfile -File apps/desktop/scripts/sign-release.ps1 `
  -Action keygen `
  -OutDir "C:\secure-keys\hajimi-drop-v1"
```

输出文件（若目标已存在会拒绝覆盖以防误毁私钥）：

- `release-signing.seed.b64`：32 字节 Ed25519 私钥种子（Base64）。**严禁提交到 Git、严禁放进代码仓库或 CI 明文日志**，请离线冷备并加密保管。
- `release-verifying.pub.b64`：32 字节 Ed25519 公钥（Base64）。

---

## 3. 替换内置公钥与生产更新地址

正式对外发布（GA）前，只需修改 `crates/hajimi-core/src/updater.rs` 中的两处常量：

1. 将 `DEFAULT_RELEASE_PUBLIC_KEY_B64` 替换为 `release-verifying.pub.b64` 中的 Base64 公钥字符串。
2. 将 `DEFAULT_UPDATE_MANIFEST_URL` 替换为真实 HTTPS 清单地址（例如 `https://releases.your-domain.com/hajimi-drop/v1/windows-x64.json`）。
3. 重新运行全套验证与发行打包脚本：
   ```powershell
   pwsh -NoProfile -File apps/desktop/scripts/windows-ci.ps1
   pwsh -NoProfile -File apps/desktop/scripts/package-windows-release.ps1
   ```

---

## 4. 为新版本产物生成并签名更新清单

假设打包产物位于 `dist/release-1.0.0/`，使用私钥离线签名并自动执行生产级验签复核：

```powershell
pwsh -NoProfile -File apps/desktop/scripts/sign-release.ps1 `
  -Action sign `
  -KeyFile "C:\secure-keys\hajimi-drop-v1\release-signing.seed.b64" `
  -EnvelopePath "dist/release-1.0.0/windows-x64.json" `
  -Version "1.0.0" `
  -InstallerFile "dist/release-1.0.0/HAJIMI-Drop_1.0.0_x64-setup.exe" `
  -InstallerUrl "https://releases.your-domain.com/hajimi-drop/v1.0.0/HAJIMI-Drop_1.0.0_x64-setup.exe" `
  -PortableFile "dist/release-1.0.0/HAJIMI-Drop-1.0.0-windows-x64-portable.zip" `
  -PortableUrl "https://releases.your-domain.com/hajimi-drop/v1.0.0/HAJIMI-Drop-1.0.0-windows-x64-portable.zip" `
  -NotesUrl "https://releases.your-domain.com/hajimi-drop/v1.0.0/CHANGELOG.md"
```

脚本会：
1. 自动计算安装包与便携 ZIP 的 SHA-256；
2. 生成 `schema_version = 1` 的 `UpdateManifest` 并使用 `updater::sign_manifest_envelope` 签名；
3. 立即调用 `updater::verify_signed_envelope` 完整复验签名、SemVer、HTTPS URL 及 SHA-256 格式。

---

## 5. 发布前独立验签核对

在上传 `windows-x64.json` 到静态托管/CDN 前，可独立核对签名信封：

```powershell
pwsh -NoProfile -File apps/desktop/scripts/sign-release.ps1 `
  -Action verify `
  -PublicKey "C:\secure-keys\hajimi-drop-v1\release-verifying.pub.b64" `
  -EnvelopePath "dist/release-1.0.0/windows-x64.json"
```

---

## 6. 密钥轮换与应急响应

若需轮换签名密钥（例行轮换或私钥疑似泄露）：

1. **计划内轮换**：先发布一个由**旧私钥**签名的过渡版本（例如 `1.1.0`），其二进制内置**新公钥**；所有老版本先升级到 `1.1.0` 后，后续版本 `1.2.0+` 改用**新私钥**签名。
2. **应急吊销（私钥泄露）**：立即从托管端撤下受影响清单与产物，使用新密钥签发新版本二进制并在官方公告页指引用户核对 `SHA256SUMS.txt` 手动覆盖安装。
