# Nova control

El estado se guarda en `%LOCALAPPDATA%\\nova-control`. Para cambiar la dirección de escucha del emparejamiento, creá `settings.json` en ese directorio:

```json
{"listen":"0.0.0.0:7447"}
```

Por defecto escucha en todas las interfaces. Usá la IP de la máquina Windows desde core y permití el puerto configurado en redes privadas mientras emparejás; Nova no modifica el firewall. Un archivo JSON o una dirección inválida se informa como error; corregilo y reiniciá la aplicación.

Conversá con Nova en el chat. Si llega un mensaje proactivo mientras la ventana está oculta o minimizada, Nova muestra una notificación; usá «Abrir» en la bandeja para volver al chat. Cerrar la ventana la oculta; «Cerrar app» termina la aplicación.

## Avatar flotante

El avatar aparece sobre las demás ventanas, muestra una insignia de atención y, al hacer clic, abre el globo de conversación. Desde la bandeja podés elegir «Ocultar avatar» o «Mostrar avatar»; la visibilidad se recuerda al reiniciar y, por defecto, está visible.

La ventana del avatar se ajusta al contenido. Limitación conocida: los píxeles transparentes dentro del recuadro del personaje aún interceptan clics destinados a otras ventanas.
