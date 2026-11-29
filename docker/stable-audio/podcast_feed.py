"""Read public podcast feeds and enclosures. Pin the actual TLS connection to a public address."""
import http.client
import ipaddress
import socket
import ssl
import time
import xml.etree.ElementTree as ET
from urllib.parse import urljoin, urlsplit

from fastapi import HTTPException

MAX_AUDIO = 512 * 1024 * 1024


def public_url(url):
    try:
        parsed = urlsplit(url)
        if parsed.scheme == "https" and parsed.hostname and parsed.port in (None, 443) and not (
                parsed.username or parsed.password or parsed.fragment or len(url) > 4096
                or any(ord(c) <= 32 or ord(c) == 127 for c in url) or "\\" in url):
            return parsed
    except (TypeError, ValueError):
        pass
    raise HTTPException(422, "Нужна публичная HTTPS-ссылка на подкаст")


def public_socket(address, timeout, *_):
    for family, socktype, proto, _, destination in socket.getaddrinfo(*address, type=socket.SOCK_STREAM):
        ip = ipaddress.ip_address(destination[0])
        if ip.version == 6 and ip.ipv4_mapped:
            ip = ip.ipv4_mapped
        if not ip.is_global or ip.is_multicast or any(ip in net for net in V6_TRANSLATION if ip.version == 6):
            continue
        sock = socket.socket(family, socktype, proto)
        try:
            sock.settimeout(timeout)
            sock.connect(destination)
            return sock
        except OSError:
            sock.close()
    raise HTTPException(422, "Адрес подкаста недоступен из публичной сети")


V6_TRANSLATION = tuple(map(ipaddress.ip_network, ("64:ff9b::/96", "64:ff9b:1::/48", "2002::/16", "2001::/32")))


def fetch(url, output, limit, deadline, closing=None):
    def check_time():
        if time.monotonic() > deadline or closing is not None and closing.is_set():
            raise HTTPException(504, "Загрузка подкаста прервана")

    for _ in range(6):
        check_time()
        parsed = public_url(url)
        host = parsed.hostname.encode("idna").decode("ascii")
        conn = http.client.HTTPSConnection(host, timeout=12, context=ssl.create_default_context())
        conn._create_connection = public_socket
        try:
            conn.request("GET", (parsed.path or "/") + ("?" + parsed.query if parsed.query else ""),
                         headers={"User-Agent": "QuasarPodcast/1.0", "Accept-Encoding": "identity"})
            res = conn.getresponse()
            if res.status in (301, 302, 303, 307, 308) and res.getheader("Location"):
                url = urljoin(url, res.getheader("Location"))
                continue
            if res.status != 200:
                raise HTTPException(422, f"Источник подкаста ответил HTTP {res.status}")
            total = 0
            while chunk := res.read1(65536):
                total += len(chunk)
                if total > limit:
                    raise HTTPException(413, "Файл подкаста превышает допустимый размер")
                check_time()
                output.write(chunk)
            return url
        except (OSError, http.client.HTTPException, UnicodeError, ValueError) as error:
            raise HTTPException(422, "Не удалось загрузить подкаст по HTTPS") from error
        finally:
            conn.close()
    raise HTTPException(422, "Слишком много перенаправлений у источника подкаста")


def episodes(raw, base):
    markup = raw.replace(b"\0", b"").upper()
    if b"<!DOCTYPE" in markup or b"<!ENTITY" in markup:
        raise HTTPException(422, "RSS с объявлениями DTD не поддерживается")
    try:
        channel = ET.fromstring(raw).find("channel")
    except ET.ParseError as error:
        raise HTTPException(422, "Не удалось прочитать RSS") from error
    if channel is None:
        raise HTTPException(422, "Укажите ссылку на RSS-ленту подкаста")
    series = (channel.findtext("title") or "Подкаст").strip()[:200]
    items = []
    for item in channel.findall("item"):
        media = next((e for e in item.findall("enclosure") if e.get("url")
                      and (not e.get("type") or e.get("type").lower().startswith("audio/")
                           or e.get("type") == "application/octet-stream")), None)
        if media is None:
            continue
        url = urljoin(base, media.get("url"))
        try:
            public_url(url)
        except HTTPException:
            continue
        title = (item.findtext("title") or "Выпуск").strip()[:240]
        items.append((item.findtext("guid") or url, title, series, url))
        if len(items) == 50:
            break
    if not items:
        raise HTTPException(422, "В RSS нет выпусков с аудиовложениями по HTTPS")
    return items
