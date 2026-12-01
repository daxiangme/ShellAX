# ShellAX 项目约定

## 版本号

- 当前已发布 `1.3.22`；**下一次升级为 `1.4.1`**。
- 此后每月发布一次，每月把中间的次版本号加 1（`1.4.1` → `1.5.1` → `1.6.1`…），末位重置为 1。月内的补丁发布只递增末位。
- 升版本需同步修改：`Cargo.toml`、`Cargo.lock`（`ssh-term-proto`）、`packaging/windows/installer.nsi`、`packaging/windows/shellax.rc`、`CHANGELOG.md`（新版本节加在最上方）。
- 打标签 `vX.Y.Z` 并推送即触发 release 工作流。
