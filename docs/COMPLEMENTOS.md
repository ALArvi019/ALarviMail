# Complementos

Un complemento es un programa externo que añade botones al mensaje abierto. Sirve para conectar el correo con herramientas de cada cual sin que su código viva en este repositorio. El contrato es el mismo que el de los complementos de [ALarviTerm](https://github.com/ALArvi019/ALarviTerm).

ALarviMail solo lanza un complemento al abrir un mensaje o al pulsar uno de sus botones, con un tiempo límite. Ninguno se queda en memoria.

## Instalar uno

Cada complemento es una carpeta dentro de `~/.config/alarvimail/plugins`. Se leen al arrancar, así que hay que reiniciar ALarviMail. La variable `ALARVIMAIL_PLUGINS_DIR` cambia la carpeta.

Un complemento se ejecuta con tus permisos. Instala solo los que hayas leído.

## El manifiesto

`plugin.json`:

```json
{ "name": "Mi complemento", "command": ["./programa.py"], "timeout": 10 }
```

`command` es el programa y sus argumentos fijos. Una ruta relativa se busca en la carpeta del complemento y un nombre suelto en el `PATH`. `timeout` va en segundos, de 1 a 60.

## El contrato

La aplicación ejecuta el programa en su carpeta, le escribe un JSON por la entrada estándar y lee otro de su salida. La salida de error se descarta.

La entrada es la misma en las dos órdenes:

```json
{
  "version": 1,
  "message": {
    "id": 42, "account": "trabajo", "folder": "INBOX",
    "from": "ana@example.com", "from_name": "Ana", "to": "yo@example.com", "cc": "",
    "subject": "Asunto", "date": 1796659562, "message_id": "<abc@example.com>",
    "links": ["https://example.com/x"],
    "text": "Texto del cuerpo, recortado a 20 000 caracteres"
  }
}
```

### Botones

`<command> message` devuelve los botones para ese mensaje, como mucho 6:

```json
{ "actions": [ { "id": "abrir", "label": "Abrir la tarea", "tone": "info" } ] }
```

`id` lleva letras sin tilde, números, guion y guion bajo, hasta 48. Con `tone` `info` u `ok` el botón va resaltado.

### Acción

`<command> action <id>` ejecuta el botón pulsado y devuelve:

```json
{ "ok": true, "message": "Hecho", "open_url": "https://example.com/tarea/12" }
```

`message` se enseña un momento al pie de la ventana, o como error si `ok` es `false`. `open_url` se abre en el navegador, solo `http` y `https`.

## Ejemplo: Jira en ALarviTerm

`examples/plugins/jira-alarviterm` detecta los correos de un ticket de Jira y añade un botón que abre en ALarviTerm la sesión de ese ticket, o la crea si no existe, con `alarviterm --session`. Los proyectos de Jira que atiende, con la carpeta, el grupo y el proyecto de ALarviTerm de cada uno, van en su `config.json`, que no se sube al repositorio. Se copia `config.example.json` y se ajusta.
