#!/usr/bin/env python3
# @author kongweiguang
"""按约定式提交生成 nnDesk Mobile GitHub Release 发布说明（Markdown）。

设计原因：GitHub CLI 的 `--generate-notes` 仅汇总已合并 Pull Request；直接提交并打标签
发布时会退化为仅含 Full Changelog 链接的空白描述。本脚本与桌面端 nnDesk、服务端
nnDesk Server 及 Kerminal 保持一致，基于上一 `v*` 标签到当前标签的真实提交自动归类
「新功能 / 改进 / 修复」，同时输出 Android / iOS 双端安装包指引与校验提示。
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

REPOSITORY_SLUG = "kongweiguang/nndesk-mobile"

# 分节顺序保持“新功能、改进、修复”，与桌面端和服务端保持统一阅读体验。
SECTION_ORDER = ("新功能", "改进", "修复")

# 约定式提交类型到分节映射；chore 仅记录版本号提升与仓库杂务，不进入面向用户的说明。
CATEGORY_BY_TYPE = {
    "feat": "新功能",
    "fix": "修复",
    "perf": "改进",
    "refactor": "改进",
    "docs": "改进",
    "build": "改进",
    "test": "改进",
    "ci": "改进",
    "style": "改进",
    "revert": "改进",
}

SUBJECT_PATTERN = re.compile(r"^(?P<type>[a-z]+)(?:\([^)]*\))?!?:\s*(?P<summary>\S.*)$")
FALLBACK_SECTION = "改进"

NOTICE_LINES = (
    "### 注意",
    "",
    "- Android 安装包已使用项目专用发布证书签名，后续版本支持直接覆盖升级；首次侧载请在系统设置中允许安装未知来源应用。",
    "- iOS `.ipa` 为未签名构建，需使用个人或开发者 Apple ID 通过 AltStore、SideStore、Sideloadly 或 TrollStore 侧载安装；权限清单不含受限私有项，兼容免费 Apple ID 签名。",
    "- 下载后请使用 `SHA256SUMS.txt` 校验安装包完整性。",
    "- nnDesk Mobile 采用 `GPL-3.0-or-later` 开源协议，配套桌面客户端 [nnDesk](https://github.com/kongweiguang/nndesk) 与自建服务端 [nnDesk Server](https://github.com/kongweiguang/nndesk-server)。",
)


def classify(subject: str) -> tuple[str, str] | None:
    """将单条提交标题映射为 `(分节, 摘要)`；返回 None 表示该提交不进入发布说明。"""
    trimmed = subject.strip()
    if not trimmed:
        return None
    match = SUBJECT_PATTERN.match(trimmed)
    if match is None:
        return (FALLBACK_SECTION, trimmed)
    section = CATEGORY_BY_TYPE.get(match.group("type"))
    if section is None:
        return None
    return (section, match.group("summary").strip())


def collect_sections(subjects: list[str]) -> dict[str, list[str]]:
    """按分节聚合提交摘要，保持提交出现顺序并按分节去重。"""
    sections: dict[str, list[str]] = {section: [] for section in SECTION_ORDER}
    for subject in subjects:
        classified = classify(subject)
        if classified is None:
            continue
        section, summary = classified
        entries = sections.setdefault(section, [])
        if summary not in entries:
            entries.append(summary)
    return sections


def render_download_section(tag: str) -> list[str]:
    """生成对应版本标签的 Android / iOS 产物与校验清单。"""
    return [
        "### 下载与安装",
        "",
        f"- **Android `arm64-v8a`（推荐，绝大多数 Android 9+ 手机与平板）**：`nnDesk-Mobile-{tag}-android-arm64-v8a.apk`（已签名精简安装包，下载后直接安装）",
        f"- **Android `x86_64`（Android 9+ 模拟器 / Chromebook / x86 平板）**：`nnDesk-Mobile-{tag}-android-x86_64.apk`（已签名精简安装包）",
        f"- **Android 通用包（含 `arm64-v8a` 与 `x86_64`）**：`nnDesk-Mobile-{tag}-android-universal.apk`（不确定设备架构时可选）",
        f"- **iOS / iPadOS（iOS 17+，`arm64`）**：`nnDesk-Mobile-{tag}-ios-arm64-unsigned.ipa`（未签名安装包，支持 AltStore / SideStore / Sideloadly / TrollStore 侧载）",
        "- **校验清单**：`SHA256SUMS.txt`",
    ]


def render_markdown(
    tag: str,
    version: str,
    sections: dict[str, list[str]],
    source_commit: str,
    previous_tag: str | None = None,
    extra_notes: str = "",
) -> str:
    """渲染完整的 GitHub Release Markdown 正文，省略空分节并附带对比链接与提交哈希。"""
    prerelease = "-" in version
    lines = [f"## nnDesk Mobile {tag}", ""]
    if prerelease:
        lines.append(
            "这是 nnDesk Mobile 预发布测试版本，面向 Android（Jetpack Compose）与 iOS / iPadOS（Swift 6 + SwiftUI）打造，底层共享 Rust + Iroh 1.5 P2P 内核。"
        )
    else:
        lines.append(
            "nnDesk 官方原生移动端远程桌面纯主控客户端（Android / iOS & iPadOS），底层共享 Rust + Iroh 1.5 P2P 内核，支持局域网 mDNS / 协助口令直连与自建服务端同账号免密信任。"
        )

    cleaned_extra = extra_notes.strip()
    if cleaned_extra:
        lines.extend(["", cleaned_extra])

    populated = [section for section in SECTION_ORDER if sections.get(section)]
    if populated:
        for section in populated:
            lines.extend(["", f"### {section}", ""])
            lines.extend(f"- {entry}" for entry in sections[section])
    elif not cleaned_extra:
        lines.extend(["", "本次发布主要包含版本维护与构建更新。"])

    lines.extend(["", *render_download_section(tag), "", *NOTICE_LINES])

    footer: list[str] = []
    if previous_tag:
        footer.append(
            f"**Full Changelog**: https://github.com/{REPOSITORY_SLUG}/compare/{previous_tag}...{tag}"
        )
    footer.append(f"提交：`{source_commit}`")
    lines.extend(["", *footer])
    return "\n".join(lines) + "\n"


def _git(arguments: list[str], repository: Path) -> subprocess.CompletedProcess[str]:
    """在目标仓库以 UTF-8 解码执行 git 子进程，避免 Windows 默认代码页损坏中文提交标题。"""
    return subprocess.run(
        ["git", *arguments],
        cwd=repository,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        check=False,
    )


def resolve_previous_tag(tag: str, repository: Path) -> str | None:
    """定位当前标签之前最近的一个 `v*` 发布标签；首个版本或浅克隆不可达时返回 None。"""
    result = _git(
        ["describe", "--tags", "--abbrev=0", "--match", "v*", f"{tag}^"],
        repository,
    )
    if result.returncode != 0:
        return None
    return result.stdout.strip() or None


def collect_subjects(tag: str, previous_tag: str | None, repository: Path) -> list[str]:
    """读取当前发布区间内的非合并提交标题；若为首个标签则读取可达全部提交。"""
    revision = f"{previous_tag}..{tag}" if previous_tag else tag
    result = _git(["log", "--no-merges", "--pretty=format:%s", revision], repository)
    if result.returncode != 0:
        raise SystemExit(f"git log failed for {revision}: {result.stderr.strip()}")
    return [line for line in result.stdout.splitlines() if line.strip()]


def resolve_commit(tag: str, repository: Path) -> str:
    """解析发布标签指向的完整提交哈希，写入发布说明便于对照源码快照。"""
    result = _git(["rev-parse", f"{tag}^{{commit}}"], repository)
    if result.returncode != 0:
        raise SystemExit(f"git rev-parse failed for {tag}: {result.stderr.strip()}")
    return result.stdout.strip()


def build_notes(
    tag: str,
    version: str,
    repository: Path,
    extra_notes: str = "",
) -> str:
    """基于仓库真实提交历史生成完整 Markdown 发布说明。"""
    previous_tag = resolve_previous_tag(tag, repository)
    subjects = collect_subjects(tag, previous_tag, repository)
    sections = collect_sections(subjects)
    source_commit = resolve_commit(tag, repository)
    return render_markdown(
        tag=tag,
        version=version,
        sections=sections,
        source_commit=source_commit,
        previous_tag=previous_tag,
        extra_notes=extra_notes,
    )


def main(argv: list[str] | None = None) -> int:
    """命令行入口：支持 CI 写文件或本地标准输出预览。"""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--tag", required=True, help="Release tag, e.g. v0.1.0")
    parser.add_argument(
        "--version",
        help="SemVer version; defaults to tag without leading 'v'",
    )
    parser.add_argument(
        "--repository",
        default=".",
        help="Git repository root; defaults to current directory",
    )
    parser.add_argument(
        "--extra-notes",
        default="",
        help="Optional extra Markdown notes prepended above auto-classified commits",
    )
    parser.add_argument(
        "--out",
        help="Output path for Markdown release notes; writes to stdout when omitted",
    )
    arguments = parser.parse_args(argv)

    repository = Path(arguments.repository).resolve()
    version = arguments.version or arguments.tag.lstrip("v")
    markdown = build_notes(
        tag=arguments.tag,
        version=version,
        repository=repository,
        extra_notes=arguments.extra_notes,
    )
    if arguments.out:
        output = Path(arguments.out)
        output.parent.mkdir(parents=True, exist_ok=True)
        output.write_text(markdown, encoding="utf-8", newline="\n")
    else:
        sys.stdout.write(markdown)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
