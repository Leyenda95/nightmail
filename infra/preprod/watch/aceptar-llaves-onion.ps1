﻿# NightMail preprod: acepta a propósito unas claves .onion nuevas. Se ejecuta a mano, nunca solo:
#
#   powershell -ExecutionPolicy Bypass -File C:\nightmail-preprod\watch\aceptar-llaves-onion.ps1
#
# La copia diaria (backup.ps1) da ERROR cada día mientras las claves .onion del servidor difieren de las que tenían
# las direcciones (guardadas en onion-keys-expected.sha256 en la carpeta de copias). Este script enseña las
# direcciones de antes y las de la última copia diaria, pregunta s/n y, solo con «s», reescribe ese archivo con las
# claves de esa copia (la siguiente copia lo encuentra igual y lo retira) y anota ACEPTADAS en backup.log.
# No imprime ninguna clave secreta: solo direcciones .onion y huellas (SHA-256) de las claves. No toca Docker, .env,
# .data ni los volúmenes. La lógica está en Invoke-AcceptOnionKeys (common.ps1), que tiene pruebas.
param(
  # Carpeta de copias. Por defecto, la elegida al ejecutar install-tasks.ps1 (config.json junto a este script).
  [string]$Destination
)

$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'common.ps1')

if (-not $Destination) {
  $config = Get-WatchConfig $PSScriptRoot
  if ($config) { $Destination = $config.BackupFolder }
}
if (-not $Destination) { throw 'No hay carpeta de copias: ejecute antes install-tasks.ps1, o indique -Destination.' }

[void](Invoke-AcceptOnionKeys $Destination)
