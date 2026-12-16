# Nova control

El estado se guarda en `%LOCALAPPDATA%\nova-control`. Para cambiar la dirección de escucha del emparejamiento, creá `settings.json` en ese directorio, por ejemplo:

```json
{"listen":"0.0.0.0:7447","nodes":["linux-1","linux-2","win-desktop","win-desktop/wsl"]}
```

Si no existe el archivo se usa esa dirección y esos nodos por defecto. Podés editar `nodes` para elegir los nodos; la lista también incluye los nodos presentes en pendientes. La pestaña Sesiones controla únicamente sesiones de gentle-shell-server; «Cerrar sesión» termina la sesión tras pedir confirmación. Un archivo JSON o una dirección inválida se informa como error; corregilo y reiniciá la aplicación. La dirección `0.0.0.0` escucha en todas las interfaces: usá la IP de la máquina Windows desde core. Permití el puerto configurado en redes privadas mientras emparejás; Nova no modifica el firewall.
