# Nova control

El estado se guarda en `%LOCALAPPDATA%\\nova-control`. Para cambiar la dirección de escucha del emparejamiento, crea `settings.json` en ese directorio:

```json
{"listen":"0.0.0.0:7447"}
```

Por defecto escucha en todas las interfaces. Usa la IP de la máquina Windows desde core y permite el puerto configurado en redes privadas mientras emparejas; Nova no modifica el firewall. Un archivo JSON o una dirección inválida se informa como error; corrígelo y reinicia la aplicación.

Conversa con Nova en el chat. Si llega un mensaje proactivo mientras la ventana está visible, aparece en el chat. Si está oculta o minimizada, aparece en el widget cuando está activado, sin notificación de Windows; si el widget está desactivado, Nova muestra una notificación de Windows. Si no se puede consultar la visibilidad de la ventana, Nova muestra una notificación de Windows y también el widget si está activado. Usa «Abrir» en la bandeja para volver al chat. Cerrar la ventana la oculta; «Cerrar app» termina la aplicación.

## iOS

Mientras Nova está activa, los mensajes aparecen en el chat y el contador muestra las notificaciones pendientes. Si llega una notificación nueva cuando la app no tiene el foco, Nova intenta mostrar una notificación local. La insignia del icono refleja el número de pendientes. Estas funciones dependen de los permisos de iOS. Cuando la app está suspendida no se muestra nada: no hay notificaciones push. Al volver a abrirla se actualizan la conversación y los pendientes.

## Ajustes

En «Dirección alternativa del core» guarda una dirección `host:puerto` para usar después de las direcciones recibidas al emparejar. Déjala vacía para desactivarla y reinicia la aplicación para aplicar cambios. El certificado del core debe incluir el host configurado; se mantiene la verificación mTLS y la CA fijada. En iOS, durante el emparejamiento se muestran la IP local disponible, la huella y los comandos para core. Mantén la app abierta; no se impide automáticamente el bloqueo de pantalla.

Abre «Ajustes» en la ventana principal o en la bandeja para activar o desactivar el widget de escritorio y el inicio automático con Windows. Esta última opción guarda la ruta de Nova en el inicio del usuario actual; para desactivarla elimina esa entrada. Si Windows no permite leer o guardar la configuración, el modal muestra un error. En «Personalidad del cerebro» elige Gentleman (por defecto) o Neutral: la preferencia es compartida por todos los clientes y se aplica al terminar la respuesta en curso.

En «Cerebro» puedes elegir el modelo y el esfuerzo del cerebro de Nova. «Por defecto» elimina la selección guardada y usa el modelo predeterminado de Pi; el selector indica entre paréntesis el modelo que Pi usa realmente. La selección guardada y el modelo activo pueden diferir si no se pudo aplicar la configuración; en ese caso se muestra un aviso de alternativa. Si el cerebro responde o se está cambiando el modelo, el cambio se rechaza como ocupado: inténtalo de nuevo cuando termine. Una vez iniciado el cambio en Pi, la operación de aplicar, guardar y, si hace falta, restaurar continúa aunque se desconecte el cliente; el resultado se comunica a los controles conectados. La interfaz espera la respuesta y no abandona solicitudes mientras sigue conectada; cancelar una solicitud abandonada sin desconexión está fuera del alcance.

En «Secretos» guarda claves sin enviarlas en la conversación: indica un nombre y los destinos autorizados, uno por línea. Nova usa el nombre, no ve el valor. En las cabeceras o variables de un servidor MCP puedes escribir `${secret:NOMBRE}`; los destinos remotos deben estar aprobados. Al editar, deja el valor vacío para conservarlo. Si falla el guardado, vuelve a escribirlo. Para usar esta sección, core debe ser compatible con secretos.

## Avatar flotante

El widget es el modo reducido de la aplicación: cuando está activado y la ventana principal está oculta, el avatar aparece sobre las demás ventanas, muestra una insignia de atención y, al hacer clic, abre el globo de conversación. Mientras la ventana principal está visible, el widget permanece oculto. Desde la bandeja puedes «Activar widget» o «Desactivar widget»; la preferencia se recuerda al reiniciar y está activada por defecto. Al iniciar se muestra la ventana principal, no el widget. Al minimizar u ocultar la ventana se activa el widget, si está habilitado.

La ventana del avatar se ajusta al contenido. Limitación conocida: los píxeles transparentes dentro del recuadro del personaje aún interceptan clics destinados a otras ventanas.
