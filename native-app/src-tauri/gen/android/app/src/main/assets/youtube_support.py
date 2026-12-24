"""Shared YouTube request policy for desktop and Android. No account data stored."""
import copy
import math
import re
import threading
import time


def is_youtube_block(error):
    message = str(error).lower()
    return any(text in message for text in (
        'not a bot', "confirm you're", 'confirm you’re', 'robô', 'bloqueou temporariamente',
        'too many requests', 'http error 429', 'status code 429'))


class YoutubeAccess:
    def __init__(self):
        self.lock = threading.Lock()
        self._key_locks = {}
        self.cache = {}
        self.next_request = 0
        self.blocked_until = 0

    def _get_key_lock(self, key):
        with self.lock:
            lock = self._key_locks.get(key)
            if lock is None:
                if len(self._key_locks) > 128:
                    for stale_key in [k for k, lk in self._key_locks.items() if not lk.locked()]:
                        self._key_locks.pop(stale_key, None)
                lock = threading.Lock()
                self._key_locks[key] = lock
            return lock

    def _execute(self, key, callback, ttl):
        wait_seconds = 0
        with self.lock:
            now = time.monotonic()
            cached = self.cache.get(key) if ttl else None
            if cached and now < cached[0]:
                return copy.deepcopy(cached[1])
            if now < self.blocked_until:
                remaining = max(1, math.ceil(self.blocked_until - now))
                raise ValueError(f'O YouTube bloqueou temporariamente as consultas. Aguarde {remaining} segundos antes de tentar novamente; se continuar, tente outra rede ou importe o áudio e use Separar com MVSEP.')
            if now < self.next_request:
                wait_seconds = self.next_request - now
                self.next_request += 2
            else:
                self.next_request = now + 2
        if wait_seconds > 0:
            time.sleep(wait_seconds)
        try:
            result = callback()
        except Exception as error:
            if is_youtube_block(error):
                with self.lock:
                    self.blocked_until = max(self.blocked_until, time.monotonic() + 60)
            raise
        if ttl:
            with self.lock:
                self.cache[key] = (time.monotonic() + ttl, copy.deepcopy(result))
                if len(self.cache) > 128:
                    expired = [k for k, (expires, _) in self.cache.items() if time.monotonic() >= expires]
                    for k in expired:
                        self.cache.pop(k, None)
                    if len(self.cache) > 128:
                        del self.cache[next(iter(self.cache))]
        return result

    def run(self, key, callback, ttl=0):
        # Single-flight per cache key so identical searches run once,
        # while multi-GB downloads (ttl=0) never block unrelated searches/metadata.
        if ttl and key is not None:
            with self._get_key_lock(key):
                return self._execute(key, callback, ttl)
        return self._execute(key, callback, ttl)


youtube_access = YoutubeAccess()


def youtube_request_options():
    # Slow down individual extractor requests and space actual media downloads.
    return dict(sleep_interval_requests=1, sleep_interval=5, max_sleep_interval=5,
                extractor_retries=1)


def youtube_catalog_fields(renderer):
    """Retain Music's artist/album without opening every search result."""
    artists, album, duration = [], '', None
    for column in renderer.get('flexColumns') or []:
        runs = column.get('musicResponsiveListItemFlexColumnRenderer', {}).get('text', {}).get('runs', [])
        for run in runs:
            text = (run.get('text') or '').strip()
            browse = run.get('navigationEndpoint', {}).get('browseEndpoint', {})
            page = browse.get('browseEndpointContextSupportedConfigs', {}).get('browseEndpointContextMusicConfig', {}).get('pageType', '')
            if page in {'MUSIC_PAGE_TYPE_ARTIST', 'MUSIC_PAGE_TYPE_USER_CHANNEL'} and text and text not in artists:
                artists.append(text)
            elif page == 'MUSIC_PAGE_TYPE_ALBUM':
                album = text
            elif not browse and re.fullmatch(r'\d{1,3}:\d{2}(?::\d{2})?', text):
                duration = 0
                for component in text.split(':'):
                    duration = duration * 60 + int(component)
    images = renderer.get('thumbnail', {}).get('musicThumbnailRenderer', {}).get('thumbnail', {}).get('thumbnails', [])
    return dict(artist=', '.join(artists), album=album, duration=duration, thumbnails=images)


def preserve_youtube_catalog_metadata(downloader):
    try:
        from yt_dlp.extractor.youtube import YoutubeMusicSearchURLIE as BaseSearch
    except ImportError:
        return
    if not hasattr(BaseSearch, '_music_reponsive_list_entry'):
        return

    class YoutubeMusicSearchURLIE(BaseSearch):
        def _music_reponsive_list_entry(self, renderer):
            entry = super()._music_reponsive_list_entry(renderer)
            if entry and renderer.get('playlistItemData', {}).get('videoId'):
                entry.update({key: value for key, value in youtube_catalog_fields(renderer).items() if value})
            return entry

    downloader.add_info_extractor(YoutubeMusicSearchURLIE(downloader))
