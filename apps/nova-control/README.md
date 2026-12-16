# Nova control

El estado se guarda en `%LOCALAPPDATA%\\nova-control`. Para cambiar la dirección de escucha del emparejamiento, creá `settings.json` en ese directorio:

```json
{"listen":"0.0.0.0:7447"}
```

Por defecto escucha en todas las interfaces. Usá la IP de la máquina Windows desde core y permití el puerto configurado en redes privadas mientras emparejás; Nova no modifica el firewall. Un archivo JSON o una dirección inválida se informa como error; corregilo y reiniciá la aplicación.

Conversá con Nova en el chat. Si llega un mensaje proactivo mientras la ventana está oculta o minimizada, Nova muestra una notificación; usá «Abrir» en la bandeja para volver al chat. Cerrar la ventana la oculta; «Cerrar app» termina la aplicación.
