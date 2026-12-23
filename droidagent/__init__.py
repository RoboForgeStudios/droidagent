"""droidagent: lightweight, cross-platform AI agent runtime & Web Mirror for Android."""

from .client import AgentError, DroidAgent
from .adb_transport import find_adb, find_scrcpy, list_devices
from .policy import Policy

__version__ = "0.1.0"
__all__ = [
    "AgentError",
    "DroidAgent",
    "Policy",
    "find_adb",
    "find_scrcpy",
    "list_devices",
]
