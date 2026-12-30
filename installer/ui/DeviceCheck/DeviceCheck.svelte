<script>
  import styles from "./DeviceCheck.module.css";

  let { api, upload, selectedSpeaker, onBack, onContinue, onSwitchSsh, onRestored, onUninstalled } = $props();
  let speaker = $derived($selectedSpeaker);
  let conn = $derived(speaker?._conn ?? { ip: speaker?.adb_address ?? speaker?.ip, transport: speaker?.transport || "adb" });
  let adbAddress = $derived(conn.ip ?? speaker?.adb_address ?? speaker?.ip);
  let problems = $derived(speaker?.problems ?? []);
  let uninstalling = $state(false);
  let restoring = $state(false);
  let restoreError = $state("");

  function checksFor(speaker) {
    if (speaker.android) {
      const modeLabel = speaker.android_mode || "не определён";
      const micText = speaker.android_mode === "max-root"
        ? (speaker.android_mic_ready ? "mic_tee готов" : "прошивка не в списке mic_tee")
        : speaker.android_mode === "max-rev5"
          ? "vqe-bridge (превью)"
          : speaker.android_mode === "station1-root"
            ? "maind / spotcmd (экспериментально)"
            : "без перехвата (экспериментально)";
      const micOk = speaker.android_mode === "max-root" ? Boolean(speaker.android_mic_ready) : Boolean(speaker.android_mode);
      return [
        [speaker.root || speaker.android_mode === "max-rev5", "Доступ", speaker.root ? "root" : speaker.android_mode === "max-rev5" ? "ADB shell (превью)" : "нужен root или SSH"],
        [speaker.arch === "arm64", "Платформа Android", `Android ${speaker.android_release || "?"} (API ${speaker.android_sdk ?? "?"}) · ${modeLabel}`],
        [micOk, "Микрофон", micText],
        [speaker.space_ok !== false, "Место в /data", speaker.need_mb != null ? `нужно до ${speaker.need_mb} МиБ` : "проверим по пакету"],
      ];
    }
    const autostartAndAliceOk = !problems.some((problem) =>
      /launch\.json|init\.d|start-stop-daemon|aplay|профил/.test(problem),
    );
    return [
      [speaker.root, "Root-доступ по ADB", speaker.root ? "есть" : "нужна разлоченная колонка"],
      [
        !speaker.android,
        "Прошивка на Linux",
        speaker.android ? "Android-Станции пока не поддерживаются" : "подходит",
      ],
      [
        Boolean(speaker.userland),
        "Микрофон Алисы",
        speaker.userland ? `библиотека ${speaker.userland}` : "не удалось определить",
      ],
      [
        autostartAndAliceOk,
        "Автозапуск и Алиса",
        autostartAndAliceOk ? "найдены" : "не подтверждены",
      ],
    ];
  }

  function technicalDetails(speaker, adbAddress) {
    return [
      ["Адрес", adbAddress],
      ["Подключение", (speaker.transport || "adb").toUpperCase()],
      ["Модель", speaker.model || "?"],
      ["Процессор", speaker.arch || "?"],
      ["Платформа", speaker.android ? `Android ${speaker.android_release || "?"} (API ${speaker.android_sdk ?? "?"})` : "Linux (Buildroot)"],
      ["Режим", speaker.android ? (speaker.android_mode || "—") : (speaker.userland || "?")],
      ["Root", speaker.root ? "есть" : "нет"],
      ["Память", speaker.ram_mb ? `${speaker.ram_mb} МБ` : "?"],
      ["Свободно места", speaker.free_mb ? `${speaker.free_mb} МБ` : "?"],
      ["Джарвис", speaker.installed || "не установлен"],
    ];
  }

  function spacePercent(available, needed) {
    if (available == null || needed == null) return null;
    return Math.max(3, available / Math.max(needed * 2, available, 1) * 100);
  }

  async function uninstall() {
    const msg = speaker?.android
      ? "Удалить YaJarvis с Android-колонки и вернуть штатный микрофон? Перезагрузка не требуется."
      : "Удалить Джарвиса с колонки? Она перезагрузится, Алиса останется как была.";
    if (uninstalling || restoring || !confirm(msg)) return;

    uninstalling = true;
    try {
      await api("POST", "/api/uninstall", conn);
      // Ждём, пока установщик проверит, что файлов на колонке больше нет.
      for (;;) {
        await new Promise((resolve) => setTimeout(resolve, 1000));
        const job = await api("GET", "/api/job");
        if (job.error) throw new Error(job.error);
        if (job.done) break;
      }
      onUninstalled();
    } catch (error) {
      alert(error.message);
    } finally {
      uninstalling = false;
    }
  }

  async function pickBackup(event) {
    const input = event.currentTarget;
    const file = input.files?.[0];
    input.value = "";
    if (!file || restoring || uninstalling || !adbAddress) return;
    restoreError = "";
    restoring = true;
    try {
      const info = await upload("/api/backup/inspect", file);
      const keys = info.secrets_included
        ? "Ключи и токены из архива заменят текущие."
        : "Текущие ключи и токены колонки сохранятся.";
      if (!confirm(`Восстановить бэкап (версия ${info.app_version || "?"}, файлов: ${info.files}) на эту колонку? Текущие настройки будут заменены. ${keys}`)) {
        return;
      }
      await api("POST", "/api/restore", { ...conn, backup_id: info.id });
      onRestored();
    } catch (error) {
      restoreError = error.message;
    } finally {
      restoring = false;
    }
  }
</script>

{#snippet tile(label, value, caption, unit, percent, lowSpace)}
  <div class={[styles.tile, lowSpace && styles.lowSpace]}>
    <span class={styles.tileLabel}>{label}</span>
    <span class={styles.tileValue}>{value}{#if unit}<small>{unit}</small>{/if}</span>
    {#if percent != null}
      <span class={styles.meter} aria-hidden="true"><i style:width={percent + "%"}></i></span>
    {/if}
    <small class={styles.tileCaption}>{caption}</small>
  </div>
{/snippet}

<div class="step-body">
  {#if speaker}
    {@const available = speaker.staging_mb ?? speaker.free_mb}
    {@const needed = speaker.need_mb}
    <span class="eyebrow">
      {adbAddress} · {speaker.installed ? `Джарвис ${speaker.installed} — обновим, настройки сохранятся` : "проверка устройства"}
    </span>
    <h1 class={styles.heading}>{speaker.model || "Колонка"}</h1>
    <div class={styles.tiles}>
      {@render tile(
        "Место для установки",
        available ?? "?",
        needed == null ? "Уточним после загрузки пакета" : `Нужно до ${needed} МиБ`,
        "МиБ",
        spacePercent(available, needed),
        speaker.space_ok === false,
      )}
      {@render tile(
        "Память",
        speaker.ram_mb || "?",
        speaker.ram_mb && speaker.ram_mb < 200 ? "впритык, но работать будет" : "хватает",
        "МБ",
      )}
      {@render tile(
        "Джарвис",
        speaker.installed || "—",
        speaker.installed ? "будет обновлён" : "ещё не установлен",
      )}
    </div>
    <ul class={styles.checks} aria-label="Проверка колонки">
      {#each checksFor(speaker) as [passed, label, description], index}
        <li class={passed ? undefined : styles.failed} style:--i={index} title={description}>
          <i aria-hidden="true"></i>
          <span>
            {label}
            {#if !passed}<small>{description}</small>{/if}
          </span>
        </li>
      {/each}
    </ul>
    <div>
      {#each problems as problem}
        <div class={[styles.message, styles.problem]}>{problem}</div>
      {/each}
      {#each speaker.notes ?? [] as note}
        <div class={styles.message}>{note}</div>
      {/each}
      {#if speaker.android && !speaker.root && speaker.ssh_port && onSwitchSsh}
        <div style="margin-top:10px;">
          <button class="btn accent" type="button" onclick={() => onSwitchSsh(speaker.ip, speaker.ssh_port)}>
            Переключиться на SSH (порт {speaker.ssh_port})
          </button>
        </div>
      {/if}
    </div>
    <details class={styles.technicalDetails}>
      <summary>Технические сведения</summary>
      <dl class={styles.technicalValues}>
        {#each technicalDetails(speaker, adbAddress) as [label, value]}
          <dt>{label}</dt>
          <dd>{value}</dd>
        {/each}
      </dl>
    </details>
    {#if speaker.installed}
      <div class={styles.extraActions}>
        <label class={[styles.restoreLink, restoring && styles.disabled]}>
          {restoring ? "Проверяю бэкап…" : "Восстановить из бэкапа…"}
          <input type="file" accept=".zip,application/zip" disabled={uninstalling || restoring} onchange={pickBackup}>
        </label>
        <button class="btn danger" type="button" onclick={uninstall} disabled={uninstalling || restoring}>{uninstalling ? "Удаляю, это до минуты…" : "Удалить Джарвиса"}</button>
      </div>
      {#if restoreError}
        <p class={styles.restoreError} role="alert">{restoreError}</p>
      {/if}
    {/if}
  {/if}
</div>

{#if speaker}
  <div class="step-footer">
    <div class="actions">
      <button class="btn ghost" type="button" onclick={onBack} disabled={uninstalling || restoring}>Назад</button>
      <button
        class="btn accent"
        type="button"
        onclick={() => onContinue(speaker)}
        disabled={uninstalling || restoring || problems.length > 0 || speaker.space_ok === false}
      >
        {speaker.installed ? "Обновить" : "Дальше"}
      </button>
    </div>
  </div>
{/if}
