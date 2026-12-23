"""Package policy & rate-limit guardrails (zero external dependencies)."""

from __future__ import annotations

from collections import deque
from dataclasses import dataclass, field
from pathlib import Path
import time


def _parse_list(val: str | list[str] | None) -> list[str]:
    if not val:
        return []
    if isinstance(val, list):
        return [str(x).strip() for x in val if str(x).strip()]
    return [x.strip() for x in val.split(",") if x.strip()]


def _match_pattern(pkg: str, patterns: list[str]) -> bool:
    for pat in patterns:
        if pat.endswith("*"):
            if pkg.startswith(pat[:-1]):
                return True
        elif pkg == pat:
            return True
    return False


@dataclass
class Policy:
    allow_packages: list[str] = field(default_factory=list)
    deny_packages: list[str] = field(default_factory=list)
    confirm_packages: list[str] = field(default_factory=list)
    max_actions_per_minute: int = 0
    _timestamps: deque[float] = field(default_factory=deque, init=False, repr=False)

    @classmethod
    def from_env(
        cls,
        allow: str | None = None,
        deny: str | None = None,
        confirm: str | None = None,
        max_rpm: int = 0,
    ) -> "Policy":
        return cls(
            allow_packages=_parse_list(allow),
            deny_packages=_parse_list(deny),
            confirm_packages=_parse_list(confirm),
            max_actions_per_minute=max(0, int(max_rpm)),
        )

    @classmethod
    def from_toml(cls, path: str | Path) -> "Policy":
        import tomllib

        data = tomllib.loads(Path(path).read_text(encoding="utf-8"))
        return cls(
            allow_packages=_parse_list(data.get("allow_packages")),
            deny_packages=_parse_list(data.get("deny_packages")),
            confirm_packages=_parse_list(data.get("confirm_packages")),
            max_actions_per_minute=max(0, int(data.get("max_actions_per_minute", 0))),
        )

    def check_package(self, package: str) -> str:
        """Return 'ok', 'deny', or 'confirm'."""
        if _match_pattern(package, self.deny_packages):
            return "deny"
        if self.allow_packages and not _match_pattern(package, self.allow_packages):
            return "deny"
        if _match_pattern(package, self.confirm_packages):
            return "confirm"
        return "ok"

    def check_rate_limit(self) -> bool:
        """Return True if action is allowed under the sliding-window rate limit."""
        if self.max_actions_per_minute <= 0:
            return True
        now = time.monotonic()
        cutoff = now - 60.0
        while self._timestamps and self._timestamps[0] < cutoff:
            self._timestamps.popleft()
        if len(self._timestamps) >= self.max_actions_per_minute:
            return False
        self._timestamps.append(now)
        return True
