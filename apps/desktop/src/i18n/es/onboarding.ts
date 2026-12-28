// Spanish texts of the `onboarding` namespace: front screen, recovery phrase, password, App.tsx and the front screen's language selector.
// This is the shape `en/onboarding.ts` must repeat.
//
// The language names and the word "Idioma" of the front screen's selector belong to `settings` (they are read from there). The
// "Reintentar ahora" button of the pending notice is `status.notices.retryNow`.

const PASSWORD = 'Contraseña';
const CANCEL = 'Cancelar';
const RETRYING = 'Reintentando…';
const COPY_PHRASE = 'Copiar';

export default {
  // App.tsx: startup screens.
  startup: {
    opening: 'Abriendo NightMail…',
    badConfigTitle: 'Configuración incompleta',
    badConfigText:
      'Faltan ajustes del núcleo (por ejemplo, la dirección del servidor). Revisa la configuración y vuelve a abrir la app.',
    profileInUseTitle: 'NightMail ya está abierto',
    profileInUseText: 'Este perfil ya está abierto en otra ventana de NightMail. Usa esa ventana o elige otro perfil.',
    // The open profile's saved network is damaged (`profileUnreadable`): it never opens, the others do.
    profileUnreadableTitle: 'No se puede abrir este perfil',
    profileUnreadableText: 'No se ha podido leer la red de este perfil. Los demás perfiles no se ven afectados.',
    chooseOther: 'Elegir otro perfil',
    failedTitle: 'No se ha podido abrir NightMail',
    retry: 'Reintentar',
  },
  // screens/Welcome.tsx
  welcome: {
    back: 'Volver',
    menu: {
      title: 'Empieza tu viaje sin registros.',
      text: 'Accede a la experiencia más privada de internet.',
      create: 'Crear un nuevo perfil',
      restore: 'Ya tengo un perfil',
    },
    // How the profile is opened on any device (accessMethod.ts).
    method: {
      createTitle: 'Protege tu perfil',
      restoreTitle: 'Elige tu método de acceso',
      methods: {
        phrase: { title: 'Mnemónica', text: 'Frase semilla (24 palabras)' },
        passkey: { title: 'Passkey', text: 'Usa un gestor de contraseñas' },
      },
      // Under «Passkey» when neither the phone nor a security key can be used (`passkeyOff`).
      passkeyOff: {
        bluetoothOff: 'Activa el Bluetooth de este equipo para usarla.',
        noBluetooth: 'Este equipo no tiene un Bluetooth compatible.',
      },
    },
    // Where the passkey is kept.
    device: {
      createTitle: '¿Dónde la guardas?',
      restoreTitle: '¿Dónde está tu passkey?',
      devices: {
        phone: { title: 'iPhone, iPad o dispositivo Android', text: 'Escanea un código QR' },
        key: { title: 'Llave de seguridad', text: 'Conéctala a este equipo' },
      },
      // Under `phone` when it cannot be chosen.
      phoneOff: {
        bluetoothOff: 'Activa el Bluetooth de este equipo para usarlo.',
        noBluetooth: 'Este equipo no tiene un Bluetooth compatible.',
      },
    },
    unlock: {
      title: 'Desbloquea NightMail',
      text: 'Escribe tu contraseña para abrir NightMail en este dispositivo.',
      password: PASSWORD,
      submit: 'Desbloquear',
      busy: 'Desbloqueando…',
    },
    create: {
      title: 'Elige una contraseña',
      text: 'Si la olvidas, solo podrás volver a entrar con la frase semilla del siguiente paso.',
      password: 'Crea una contraseña',
      submit: 'Continuar',
    },
    // Creating or restoring with a passkey: the notice before restoring, the password, and the request (PasskeyCode.tsx).
    passkey: {
      introTitle: 'Autenticación requerida',
      introText: {
        phone: 'Escanea el código con tu dispositivo y confirma con tu huella, tu cara o tu PIN.',
        key: 'Ten a mano tu llave y su PIN.',
      },
      continue: 'Continuar',
      passwordText: 'Si la olvidas, solo podrás volver a entrar con tu passkey.',
      restoreSubmit: 'Crear perfil',
      title: 'Sigue en tu iPhone, iPad o Android',
      failedTitle: 'No se ha podido continuar',
      text: 'Activa el Bluetooth del dispositivo y escanea el código con la cámara.',
      qrAlt: 'Código QR para escanear con tu dispositivo',
      status: {
        opening: 'Preparando el código…',
        scan: 'Esperando a tu dispositivo…',
        again: 'Falta un paso. Escanea también este código.',
        connecting: 'Dispositivo detectado. Conectando…',
        confirm: 'Confirma en tu iPhone, iPad o Android.',
      },
      notices: {
        nothingHeard: 'Este equipo no recibe ninguna señal de Bluetooth. Comprueba que lo tiene activado.',
        phoneNotHeard: 'No se detecta tu dispositivo. Acércalo y activa su Bluetooth.',
        otherCode: 'Tu dispositivo ha escaneado otro código. Escanea este.',
      },
      // With a security key, Windows asks for everything in its own window.
      key: {
        title: 'Sigue en la ventana de Windows',
        opening: 'Abriendo la ventana de Windows…',
        waiting: 'Esperando a tu llave…',
        step: (step: number, steps: number) => `Paso ${step} de ${steps}`,
        // Windows may leave its window open after cancelling here.
        closeWindow: 'Cierra también la ventana de Windows.',
      },
      cancel: CANCEL,
      retry: 'Reintentar',
    },
    showPhrase: {
      title: 'Tu frase semilla',
      text: 'No enseñes nunca tu frase semilla. Cualquiera que la tenga puede hacerse con tu perfil.',
      copy: COPY_PHRASE,
      saved: 'He guardado mi frase semilla',
      submit: 'Crear perfil',
      busy: 'Creando tu perfil…',
      // The core no longer holds these words (`notFound`).
      lost: 'Esa frase semilla ya no sirve. Vuelve a elegir la contraseña para crear otra.',
    },
    restore: {
      title: 'Restaura tu perfil',
      text: 'Pega o escribe tus 24 palabras en orden, separadas por espacios.',
      phrase: 'Frase semilla',
      password: 'Contraseña para este dispositivo',
      submit: 'Restaurar',
      busy: 'Restaurando…',
      notFinished: 'La restauración no ha terminado',
      recoveringTitle: 'Recuperando tus direcciones',
      recoveringText:
        'Buscamos en Midnight los bonos y las direcciones que salen de tu frase semilla. Puede tardar, así que no ' +
        'cierres la app.',
    },
    confirmPassword: 'Confirma la contraseña',
  },
  // screens/Accounts.tsx and accounts.ts: several accounts on one device ("Elige un perfil").
  accounts: {
    // Another device of the profile signed this one out: the profile is gone from here (`signedOut.ts`).
    signedOut: 'Tu sesión se ha cerrado desde otro dispositivo.',
    signedOutOk: 'Entendido',
    title: 'Elige un perfil',
    text: 'Estos son los perfiles guardados en este dispositivo. Cada uno se abre con su propia contraseña.',
    name: (n: number): string => `Perfil ${n}`,
    // `day`: "18 nov 2026" (`formatDay`).
    created: (day: string): string => `Creado el ${day}`,
    recentlyUsed: 'Usado recientemente',
    // The tag of a profile whose saved network is damaged: the core does not open it.
    unreadable: 'No se puede abrir',
    // The "+" button of the list and the title of the screen it opens.
    newProfile: 'Nuevo perfil',
    newProfileText: 'Elige la red que usará este perfil.',
    network: 'Red',
    networks: {
      local: { title: 'Local', text: 'Una red de pruebas en este ordenador.' },
      preprod: { title: 'Preprod', text: 'La red de pruebas de Midnight.' },
      mainnet: { title: 'Mainnet', text: 'La red principal de Midnight.' },
    },
    soon: 'Pronto',
    // The local network cannot work on this computer (it is not set up here).
    notInstalled: 'No instalada',
    continue: 'Continuar',
    backToAccounts: 'Volver a mis perfiles',
    failed: 'No se ha podido cambiar de perfil. Vuelve a intentarlo.',
    loadFailed: 'No se ha podido leer la lista de perfiles.',
    retry: 'Reintentar',
  },
  // screens/SeedReveal.tsx: the "Frase semilla" card of Settings.
  seedReveal: {
    askTitle: 'Ver tu frase semilla',
    askText: 'Escribe tu contraseña. Antes, comprueba que nadie más ve la pantalla.',
    password: PASSWORD,
    empty: 'Escribe tu contraseña.',
    cancel: CANCEL,
    show: 'Mostrar',
    busy: 'Comprobando…',
    title: 'Tu frase semilla',
    hint:
      'Apúntala en papel y guárdala en un lugar seguro, sin conexión. No la compartas con nadie: quien tenga estas 24 ' +
      'palabras controla tu perfil.',
    copy: COPY_PHRASE,
    close: 'Cerrar',
  },
  // screens/Recovery.tsx: result of the restore and its retry.
  recovery: {
    intro: 'Esto es lo que hemos recuperado de Midnight:',
    // `what`: the slot kind already written in this language (`slotKindName`, from `mail.slotKind`): "buzón", "alias".
    missingName: (what: string): string => `Falta el nombre de un ${what}`,
    missingNameText: (what: string): string =>
      `No hemos podido leer el nombre del ${what}. Escríbelo tal como lo elegiste y comprobaremos que coincide.`,
    nameLabel: (what: string): string => `Nombre del ${what}`,
    later: 'También puedes poner el nombre más tarde, en «Direcciones».',
    doneTitle: 'Restauración terminada',
    sentNote:
      'Perfil restaurado. Los correos nuevos irán llegando. Tu historial anterior puedes traerlo desde una copia o ' +
      'desde otro equipo, en Ajustes.',
    continue: 'Continuar',
    retry: 'Reintentar restauración',
    retrying: RETRYING,
    notCompleted: 'La restauración no se ha completado.',
    safe:
      'Tu frase semilla ya está guardada y cifrada en este dispositivo. Hasta que termine la restauración no puedes ' +
      'usar el plan ni las direcciones.',
  },
  // screens/ResumeNotices.tsx
  resume: {
    retrying: RETRYING,
    meanwhile: 'Mientras tanto, puedes seguir usando la app.',
  },
  // screens/PasswordChange.tsx and screens/password.ts (Settings; the pair's rules also apply on the front screen).
  password: {
    title: 'Cambiar la contraseña',
    text: 'Después, desbloquea NightMail con la contraseña nueva.',
    current: 'Contraseña actual',
    next: 'Contraseña nueva',
    repeat: 'Repite la contraseña nueva',
    cancel: CANCEL,
    submit: 'Cambiar la contraseña',
    busy: 'Cambiando…',
    mismatch: 'Las contraseñas no coinciden.',
    typeCurrent: 'Escribe tu contraseña actual.',
    typeNext: 'Escribe la contraseña nueva.',
    repeatNext: 'Repite la contraseña nueva.',
    same: 'La contraseña nueva es igual a la actual.',
    notChanged: 'No se ha cambiado la contraseña.',
  },
  // screens/Welcome.tsx: the profile name when creating or restoring (accounts.ts, `set_account_name`).
  profileName: {
    label: 'Nombre del perfil',
    empty: 'Escribe un nombre.',
    tooLong: (max: number): string => `Usa como máximo ${max} caracteres.`,
  },
  // screens/DeleteProfile.tsx: deleting a profile from this computer (the trash can of each box in the profile list
  // and the Settings card). Only this computer's files.
  deleteProfile: {
    // `name`: the profile's name as the list shows it ("Perfil 2" or the one chosen). Trash can's accessible name.
    trashLabel: (name: string): string => `Eliminar ${name} de este ordenador`,
    title: 'Eliminar perfil de este ordenador',
    // `name`: as in `trashLabel`.
    which: (name: string): string => `Perfil: ${name}`,
    words: 'Si no tienes las 24 palabras ni tu passkey, perderás este perfil para siempre y toda su información.',
    password: 'Contraseña de este perfil',
    empty: 'Escribe la contraseña de este perfil.',
    cancel: CANCEL,
    submit: 'Eliminar perfil',
    busy: 'Eliminando…',
    inUse: 'Este perfil está abierto en otra ventana de NightMail. Cierra esa ventana y vuelve a intentarlo.',
    sessionBusy:
      'Ahora no se puede eliminar el perfil porque hay una operación en marcha. Espera a que termine y vuelve a intentarlo.',
    notFound: 'Este perfil ya no está en este ordenador.',
    deleted: (name: string): string => `Perfil eliminado: ${name}.`,
    // Settings card for the open profile.
    cardTitle: 'Eliminar perfil',
    cardText: 'Borra este perfil de este ordenador. Antes de hacerlo, comprueba que tienes sus 24 palabras o tu passkey.',
    cardButton: 'Eliminar perfil de este ordenador',
  },
};
