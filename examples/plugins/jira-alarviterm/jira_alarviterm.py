#!/usr/bin/env python3
"""Complemento de ALarviMail: en los correos de un ticket de Jira, un botón
abre en ALarviTerm la sesión de ese ticket, o la crea si no existe.

Los proyectos de Jira que se atienden, y la carpeta, el grupo y el proyecto
de ALarviTerm de cada uno, van en config.json, junto a este fichero. Ver
config.example.json.
"""
import json
import os
import re
import subprocess
import sys
import tempfile
import time

HERE = os.path.dirname(os.path.abspath(__file__))
KEY = re.compile(r"\b([A-Z][A-Z0-9]{1,9}-\d{1,7})\b")


def config():
    try:
        with open(os.path.join(HERE, "config.json"), encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return {"projects": {}}


def ticket(msg, projects):
    """Clave del ticket si el correo es de Jira y de un proyecto configurado."""
    links = msg.get("links") or []
    subject = msg.get("subject") or ""
    from_jira = "jira" in subject.lower() or "jira" in (msg.get("from_name") or "").lower() or any(
        "atlassian.net/browse/" in l for l in links
    )
    if not from_jira:
        return None, None
    for text in [subject] + links:
        for key in KEY.findall(text):
            if key.split("-")[0] in projects:
                url = next((l for l in links if l.split("?")[0].endswith("/browse/" + key)), None)
                return key, url
    return None, None


def first_line(path, wait):
    """Primera línea que escriba la orden, o None si no llega a tiempo."""
    end = time.monotonic() + wait
    while time.monotonic() < end:
        try:
            with open(path, encoding="utf-8") as f:
                line = f.readline()
            if line.endswith("\n"):
                return line
        except OSError:
            pass
        time.sleep(0.2)
    return None


def open_session(key, url, subject, proj):
    args = ["alarviterm", "--session", key]
    for opt in ("cwd", "group", "project"):
        if proj.get(opt):
            args += ["--" + opt, proj[opt]]
    # Solo el asunto y el enlace: el cuerpo del correo es texto ajeno.
    prompt = subject.strip() + ("\n" + url if url else "")
    args += ["--prompt", prompt]
    out = tempfile.NamedTemporaryFile(prefix="alarvimail-jira-", suffix=".json", delete=False)
    out.close()
    try:
        # Desligada de ALarviMail: si ALarviTerm estaba cerrado, este proceso
        # pasa a ser la aplicación y tiene que seguir vivo al cerrar el correo.
        with open(out.name, "w") as sink:
            subprocess.Popen(
                args,
                stdin=subprocess.DEVNULL,
                stdout=sink,
                stderr=subprocess.DEVNULL,
                start_new_session=True,
                close_fds=True,
            )
    except OSError as e:
        os.unlink(out.name)
        return {"ok": False, "message": f"No se pudo lanzar ALarviTerm: {e}"}
    line = first_line(out.name, 20)
    try:
        os.unlink(out.name)
    except OSError:
        pass
    try:
        r = json.loads(line) if line else None
    except ValueError:
        r = None
    if not r:
        return {"ok": False, "message": "ALarviTerm no ha respondido. Si estaba abierto desde antes, ciérralo y vuelve a abrirlo."}
    if not r.get("ok"):
        return {"ok": False, "message": f"ALarviTerm: {r.get('error', 'error desconocido')}"}
    what = {
        "opened": "abierta",
        "started": "retomada",
        "resumed": "retomada desde la conversación guardada",
        "created": "creada",
    }.get(r.get("action"), "abierta")
    return {"ok": True, "message": f"Sesión {key} {what} en ALarviTerm"}


def main():
    cmd = sys.argv[1] if len(sys.argv) > 1 else ""
    data = json.load(sys.stdin)
    msg = data.get("message") or {}
    projects = config().get("projects", {})
    key, url = ticket(msg, projects)
    if cmd == "message":
        actions = []
        if key:
            actions.append({"id": "abrir", "label": f"Abrir {key} en ALarviTerm", "tone": "info"})
        print(json.dumps({"actions": actions}))
    elif cmd == "action":
        if not key:
            print(json.dumps({"ok": False, "message": "Este correo no es de un ticket configurado"}))
            return
        proj = projects[key.split("-")[0]]
        print(json.dumps(open_session(key, url, msg.get("subject") or "", proj)))
    else:
        print(json.dumps({}))


if __name__ == "__main__":
    main()
