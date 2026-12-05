from __future__ import annotations

import asyncio
import json
from dataclasses import dataclass
from typing import Any


@dataclass(slots=True)
class Event:
    name: str
    data: dict[str, Any]


class EventBroker:
    """Fan-out SSE broker usable from worker threads.

    Each subscriber gets a bounded queue; a slow browser loses old progress
    frames but the next frame still carries a complete import snapshot, so the
    UI is self-healing.
    """

    def __init__(self, queue_size: int = 128) -> None:
        self._subscribers: set[asyncio.Queue[Event]] = set()
        self._loop: asyncio.AbstractEventLoop | None = None
        self._queue_size = queue_size

    def bind(self, loop: asyncio.AbstractEventLoop) -> None:
        self._loop = loop

    def subscribe(self) -> asyncio.Queue[Event]:
        queue: asyncio.Queue[Event] = asyncio.Queue(maxsize=self._queue_size)
        self._subscribers.add(queue)
        return queue

    def unsubscribe(self, queue: asyncio.Queue[Event]) -> None:
        self._subscribers.discard(queue)

    def publish(self, name: str, data: dict[str, Any]) -> None:
        event = Event(name=name, data=data)
        loop = self._loop
        if loop is None or loop.is_closed():
            return
        try:
            loop.call_soon_threadsafe(self._deliver, event)
        except RuntimeError:
            # Loop is shutting down.
            pass

    def _deliver(self, event: Event) -> None:
        for queue in list(self._subscribers):
            if queue.full():
                try:
                    queue.get_nowait()
                except asyncio.QueueEmpty:
                    pass
            try:
                queue.put_nowait(event)
            except asyncio.QueueFull:
                pass

    @staticmethod
    def format(event: Event) -> str:
        payload = json.dumps(event.data, ensure_ascii=False, default=str, separators=(",", ":"))
        return f"event: {event.name}\ndata: {payload}\n\n"

    @staticmethod
    def format_heartbeat() -> str:
        return ": heartbeat\n\n"

    @property
    def subscriber_count(self) -> int:
        return len(self._subscribers)
