//! QuickSign dialogs: create a signature from an image, unlock a
//! password-protected one, and manage the saved ones.

import { useEffect, useRef, useState } from "react";
import { INKS, SignaturePad, type SignaturePadHandle } from "./SignaturePad";
import { ask, open as openDialog, save as saveDialog } from "@tauri-apps/plugin-dialog";
import { baseName, store, useAppState } from "../../store";
import { cmdQuickSignDelete, cmdQuickSignDir, cmdQuickSignLoad, cmdQuickSignSave, cmdReadImage, type SavedSignature } from "../../ipc";
import {
  cmdVaultAdd,
  cmdVaultBackup,
  cmdVaultChangePassword,
  cmdVaultCreate,
  cmdVaultDelete,
  cmdVaultMoveIn,
  cmdVaultRename,
  cmdVaultRestore,
  cmdVaultSetAside,
  cmdVaultUnlock,
  type VaultEntry,
} from "../../ipc";
import { prepareSignature, signatureFromPng, type PreparedSignature } from "../../quicksign";

import { tr } from "../../i18n";

const close = () => store.setDialog(null);
const errText = (e: unknown) => (e as { message?: string }).message ?? String(e);

const MIN_VAULT_PASSWORD = 8;
const vaultPwProblem = (a: string, b: string) =>
  [...a].length < MIN_VAULT_PASSWORD ? tr("Use a password of at least 8 characters") : a !== b ? tr("The passwords don't match") : null;
const vaultError = (e: unknown) => (errText(e) === "wrong password" ? tr("Wrong password — try again") : errText(e));

function Modal({ title, onClose, children }: { title: string; onClose: () => void; children: React.ReactNode }) {
  return (
    <div className="modal-backdrop" onMouseDown={onClose}>
      <div className="modal" role="dialog" aria-modal="true" aria-label={title} onMouseDown={(e) => e.stopPropagation()} onKeyDown={(e) => e.key === "Escape" && onClose()}>
        <h2>{title}</h2>
        {children}
      </div>
    </div>
  );
}

/** QuickSign ▸ Create New Signature: from a JPG, GIF or PNG file, or drawn. */
export function QuickSignNewDialog() {
  const [mode, setMode] = useState<"file" | "draw">("file");
  const pad = useRef<SignaturePadHandle | null>(null);
  const [ink, setInk] = useState(INKS[1].color);
  const [drawn, setDrawn] = useState(false);
  const [file, setFile] = useState<{ b64: string; name: string } | null>(null);
  const [sigFile, setSig] = useState<PreparedSignature | null>(null);
  const [removeWhite, setRemoveWhite] = useState(true);
  const [name, setName] = useState(() => tr("My signature"));
  const [keep, setKeep] = useState(true);
  const vault = useAppState().vault;
  const [where, setWhere] = useState<"vault" | "own" | "plain">(() => (vault.exists ? "vault" : "plain"));
  const lock = where === "own";
  const inVault = keep && where === "vault";
  const [pw1, setPw1] = useState("");
  const [pw2, setPw2] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function prepare(b64: string, white: boolean) {
    try {
      setSig(await prepareSignature(b64, white));
      setError(null);
    } catch (e) {
      setSig(null);
      setError(errText(e));
    }
  }

  async function choose() {
    const p = await openDialog({ multiple: false, filters: [{ name: "Signature image", extensions: ["png", "jpg", "jpeg", "gif"] }] });
    if (typeof p !== "string") return;
    try {
      const { b64 } = await cmdReadImage(p);
      const fname = baseName(p) || "signature";
      setFile({ b64, name: fname });
      if (name === "My signature" || !name.trim()) setName(fname.replace(/\.[^.]+$/, ""));
      await prepare(b64, removeWhite);
    } catch (e) {
      setError(tr("Could not read that image: {0}", errText(e)));
    }
  }

  const pwProblem = inVault
    ? vault.unlocked
      ? null
      : vault.exists
        ? pw1
          ? null
          : tr("Enter the password of your signature vault")
        : vaultPwProblem(pw1, pw2)
    : keep && lock ? (pw1.length < 4 ? tr("Use a password of at least 4 characters") : pw1 !== pw2 ? tr("The passwords don't match") : null) : null;

  async function place() {
    if (pwProblem) return;
    setBusy(true);
    try {
      let sig = mode === "file" ? sigFile : null;
      if (mode === "draw") {
        const png = await pad.current?.png();
        if (!png) throw new Error(tr("draw your signature first"));
        sig = await prepareSignature(png, false);
      }
      if (!sig) return;
      let note: string | undefined;
      if (inVault && vault.exists && !vault.unlocked) {
        // A wrong password: stay here and ask again.
        try {
          await cmdVaultUnlock(pw1);
        } catch (e) {
          setPw1("");
          setError(vaultError(e));
          return;
        }
      }
      if (inVault) {
        try {
          if (!vault.exists) await cmdVaultCreate(pw1);
          await cmdVaultAdd(name, sig.png);
          note = tr("Signature “{0}” saved in the signature vault", name);
        } catch (e) {
          note = tr("Could not keep the signature ({0}) — placing it this once", errText(e));
        }
        await store.loadVault();
      } else if (keep) {
        try {
          await cmdQuickSignSave(name, sig.png, lock ? pw1 : undefined);
          await store.loadSignatures();
          note = lock
            ? tr("Signature “{0}” saved, locked with a password — next time choose it from Security ▸ QuickSign", name)
            : tr("Signature “{0}” saved — next time choose it from Security ▸ QuickSign", name);
        } catch (e) {
          // Keeping it failed (e.g. the folder is blocked): still let the user sign.
          note = tr("Could not keep the signature ({0}) — placing it this once", errText(e));
        }
      }
      close();
      store.placeSignature(sig, name, note);
    } catch (e) {
      setError(errText(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <Modal title={tr("Create New Signature")} onClose={close}>
      <div className="qs-modes" role="tablist" aria-label="Signature source">
        <button role="tab" aria-selected={mode === "file"} className={mode === "file" ? "on" : ""} onClick={() => setMode("file")}>
          {tr("From File")}
        </button>
        <button role="tab" aria-selected={mode === "draw"} className={mode === "draw" ? "on" : ""} onClick={() => setMode("draw")}>
          {tr("Draw")}
        </button>
      </div>
      {mode === "file" ? (
        <>
          <p className="muted">{tr("Choose a photo or scan of your handwritten signature (JPG, GIF or PNG). Sign on white paper with a dark pen for the best result.")}</p>
          <div className="qs-pick">
            <button onClick={() => void choose()}>{file ? tr("Choose Another Image…") : tr("Choose Image…")}</button>
            <span className="muted">{file?.name ?? tr("No image chosen")}</span>
          </div>
          <div className="qs-preview" aria-label="Signature preview">
            {sigFile ? <img src={`data:image/png;base64,${sigFile.png}`} alt={tr("Signature preview")} /> : <span className="muted">{tr("The signature appears here")}</span>}
          </div>
          <label className="inline-check">
            <input
              type="checkbox"
              checked={removeWhite}
              onChange={(e) => {
                setRemoveWhite(e.target.checked);
                if (file) void prepare(file.b64, e.target.checked);
              }}
            />{" "}
            {tr("Make the white background transparent")}
          </label>
        </>
      ) : (
        <>
          <p className="muted">{tr("Sign in the box with your mouse, trackpad or pen.")}</p>
          <div className="qs-pad">
            <SignaturePad ref={pad} ink={ink} onChange={(empty) => setDrawn(!empty)} />
            <span className="qs-pad-line" aria-hidden="true" />
          </div>
          <div className="qs-pad-tools">
            {INKS.map((k) => (
              <label key={k.color} className="inline-check">
                <input type="radio" name="ink" checked={ink === k.color} onChange={() => setInk(k.color)} /> {tr(`${k.label} ink`)}
              </label>
            ))}
            <button onClick={() => pad.current?.clear()} disabled={!drawn}>
              {tr("Clear")}
            </button>
          </div>
        </>
      )}
      <label>
        {tr("Name")}
        <input aria-label="Signature name" value={name} onChange={(e) => setName(e.target.value)} />
      </label>
      <label className="inline-check">
        <input type="checkbox" checked={keep} onChange={(e) => setKeep(e.target.checked)} /> {tr("Keep this signature in Stitchup for next time")}
      </label>
      {keep && (
        <div className="qs-where" role="radiogroup" aria-label="Where to keep the signature">
          <label className="inline-check">
            <input type="radio" name="where" checked={where === "vault"} onChange={() => setWhere("vault")} /> {tr("In the signature vault: encrypted, one password for all (recommended)")}
          </label>
          <label className="inline-check">
            <input type="radio" name="where" checked={where === "own"} onChange={() => setWhere("own")} /> {tr("Protect it with a password")}
          </label>
          <label className="inline-check">
            <input type="radio" name="where" checked={where === "plain"} onChange={() => setWhere("plain")} /> {tr("Without a password")}
          </label>
        </div>
      )}
      {inVault && vault.unlocked && <p className="muted">{tr("The vault is open: the signature is added to it.")}</p>}
      {inVault && !vault.unlocked && (
        <div className="qs-passwords">
          <input type="password" aria-label="Vault password" placeholder={tr("Vault password")} value={pw1} onChange={(e) => setPw1(e.target.value)} autoComplete="off" />
          {!vault.exists && (
            <>
              <input type="password" aria-label="Repeat vault password" placeholder={tr("Repeat password")} value={pw2} onChange={(e) => setPw2(e.target.value)} autoComplete="new-password" />
              <p className="muted">{tr("This makes your signature vault. A forgotten password can't be recovered by anyone, so keep it somewhere safe.")}</p>
            </>
          )}
        </div>
      )}
      {keep && lock && (
        <div className="qs-passwords">
          <input type="password" aria-label="Signature password" placeholder={tr("Password")} value={pw1} onChange={(e) => setPw1(e.target.value)} autoComplete="new-password" />
          <input type="password" aria-label="Repeat password" placeholder={tr("Repeat password")} value={pw2} onChange={(e) => setPw2(e.target.value)} autoComplete="new-password" />
          <p className="muted">{tr("The signature is stored encrypted; Stitchup asks for this password every time it is used. A forgotten password can't be recovered — create the signature again.")}</p>
        </div>
      )}
      {keep && where === "plain" && <p className="muted">{tr("Kept without a password, anyone using this computer account can place it.")}</p>}
      {(error || ((mode === "file" ? sigFile : drawn) && pwProblem)) && <p className="qs-error" role="alert">{error ?? pwProblem}</p>}
      <div className="modal-actions">
        <button onClick={() => void place()} disabled={!(mode === "file" ? sigFile : drawn) || !!pwProblem || busy}>
          {keep ? tr("Save & Place Signature") : tr("Place Signature")}
        </button>
        <button onClick={close}>{tr("Cancel")}</button>
      </div>
    </Modal>
  );
}

/** Password prompt for a locked signature. */
export function QuickSignUnlockDialog() {
  const app = useAppState();
  const sig = app.unlockSignature;
  const [pw, setPw] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (!sig) return null;
  async function unlock() {
    if (!sig) return;
    setBusy(true);
    try {
      const png = await cmdQuickSignLoad(sig.id, pw);
      close();
      store.placeSignature(await signatureFromPng(png), sig.name);
    } catch (e) {
      setError(errText(e) === "wrong password" ? tr("Wrong password — try again") : errText(e));
      setPw("");
    } finally {
      setBusy(false);
    }
  }
  return (
    <Modal title={`Unlock “${sig.name}”`} onClose={close}>
      <p>{tr("This signature is protected. Enter its password to place it.")}</p>
      <input
        type="password"
        aria-label="Signature password"
        value={pw}
        autoFocus
        onChange={(e) => setPw(e.target.value)}
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === "Enter" && pw) void unlock();
        }}
      />
      {error && <p className="qs-error" role="alert">{error}</p>}
      <div className="modal-actions">
        <button onClick={() => void unlock()} disabled={!pw || busy}>
          {busy ? tr("Unlocking…") : tr("Unlock & Place")}
        </button>
        <button onClick={close}>{tr("Cancel")}</button>
      </div>
    </Modal>
  );
}

/** Unlock the vault, or make one. */
function VaultLocked() {
  const vault = useAppState().vault;
  const [making, setMaking] = useState(false);
  const [restore, setRestore] = useState<string | null>(null);
  const [pw1, setPw1] = useState("");
  const [pw2, setPw2] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const problem = making ? vaultPwProblem(pw1, pw2) : null;

  async function go() {
    if (!pw1 || problem || busy) return;
    setBusy(true);
    setError(null);
    try {
      if (restore) {
        const n = await cmdVaultRestore(restore, pw1);
        store.notify(tr("Signature vault restored, signatures in it: {0}", n));
      } else if (making) await cmdVaultCreate(pw1);
      else if (await cmdVaultUnlock(pw1)) store.notify(tr("The vault file was damaged. The previous copy was put back; the last change may be missing."));
      await store.loadVault();
    } catch (e) {
      setError(vaultError(e));
      setPw1("");
      setPw2("");
      setBusy(false);
    }
  }
  async function chooseBackup() {
    const p = await openDialog({ multiple: false, filters: [{ name: tr("Signature vault"), extensions: ["vault"] }] });
    if (typeof p === "string") {
      setError(null);
      setRestore(p);
    }
  }
  async function forgotten() {
    const yes = await ask(tr("Without the password nobody can open this vault, not even Stitchup. The vault can be put away under another name, so that you can make a new one. If you remember the password later, the old file can still be restored. Put it away now?"), {
      title: tr("Forgotten password"),
      kind: "warning",
    });
    if (!yes) return;
    try {
      store.notify(tr("The old vault is now: {0}", await cmdVaultSetAside()));
      await store.loadVault();
    } catch (e) {
      setError(errText(e));
    }
  }

  const asks = vault.exists || making || !!restore;
  return (
    <div className="vault-box">
      <p className="muted">
        {restore
          ? tr("Enter the password this backup was made with.")
          : vault.exists
            ? tr("The vault is locked. Enter its password to see and place your signatures.")
            : making
              ? tr("Choose one password for the whole vault. A forgotten password can't be recovered by anyone, so keep it somewhere safe.")
              : tr("Keep all your signatures in one encrypted file with one password. Without the password not even their names can be read.")}
      </p>
      {asks && (
        <div className="vault-form">
          <input type="password" aria-label="Vault password" placeholder={tr("Vault password")} value={pw1} autoFocus autoComplete={making ? "new-password" : "off"} onChange={(e) => setPw1(e.target.value)} onKeyDown={(e) => e.key === "Enter" && !making && void go()} />
          {making && <input type="password" aria-label="Repeat vault password" placeholder={tr("Repeat password")} value={pw2} autoComplete="new-password" onChange={(e) => setPw2(e.target.value)} onKeyDown={(e) => e.key === "Enter" && void go()} />}
        </div>
      )}
      {(error || (making && pw1 && problem)) && <p className="qs-error" role="alert">{error ?? problem}</p>}
      <div className="vault-tools">
        {asks ? (
          <button className="primary" onClick={() => void go()} disabled={!pw1 || !!problem || busy}>
            {busy ? tr("One moment…") : restore ? tr("Restore") : making ? tr("Create Vault") : tr("Unlock")}
          </button>
        ) : (
          <>
            <button onClick={() => setMaking(true)}>{tr("Create Vault…")}</button>
            <button onClick={() => void chooseBackup()}>{tr("Restore a Backup…")}</button>
          </>
        )}
        {(making || restore) && (
          <button
            onClick={() => {
              setMaking(false);
              setRestore(null);
              setPw1("");
              setPw2("");
              setError(null);
            }}>
            {tr("Cancel")}
          </button>
        )}
        {vault.exists && <button onClick={() => void forgotten()}>{tr("Forgotten password…")}</button>}
      </div>
    </div>
  );
}

function VaultRow({ s }: { s: VaultEntry }) {
  const [mode, setMode] = useState<"" | "rename" | "delete">("");
  const [name, setName] = useState(s.name);
  const [error, setError] = useState<string | null>(null);
  async function run(f: () => Promise<void>, done: string) {
    try {
      await f();
      setMode("");
      setError(null);
      store.notify(done);
    } catch (e) {
      setError(errText(e));
    }
    await store.loadVault();
  }
  const rename = () => name.trim() && void run(() => cmdVaultRename(s.id, name), tr("Signature renamed to “{0}”", name.trim()));
  return (
    <li className="qs-row">
      <span className="qs-thumb">
        <img src={`data:image/png;base64,${s.preview}`} alt="" />
      </span>
      <span className="qs-name">
        {mode === "rename" ? (
          <input aria-label="New name" value={name} autoFocus onChange={(e) => setName(e.target.value)} onKeyDown={(e) => e.key === "Enter" && rename()} />
        ) : (
          <>
            <b>{s.name}</b>
            <span className="muted"> — {new Date(s.created * 1000).toLocaleDateString()}</span>
          </>
        )}
      </span>
      {mode ? (
        <span className="qs-confirm">
          {mode === "rename" ? (
            <button onClick={rename} disabled={!name.trim()}>
              {tr("Rename")}
            </button>
          ) : (
            <button onClick={() => void run(() => cmdVaultDelete(s.id), tr("Signature “{0}” deleted", s.name))}>{tr("Delete")}</button>
          )}
          <button onClick={() => setMode("")}>{mode === "rename" ? tr("Cancel") : tr("Keep")}</button>
        </span>
      ) : (
        <span className="qs-actions">
          <button
            onClick={() => {
              close();
              void store.useVaultSignature(s);
            }}>
            {tr("Place")}
          </button>
          <button
            onClick={() => {
              setName(s.name);
              setMode("rename");
            }}>
            {tr("Rename…")}
          </button>
          <button onClick={() => setMode("delete")}>{tr("Delete…")}</button>
        </span>
      )}
      {error && <span className="qs-error">{error}</span>}
    </li>
  );
}

function VaultOpen() {
  const vault = useAppState().vault;
  const [form, setForm] = useState<"" | "password" | "restore">("");
  const [source, setSource] = useState("");
  const [old, setOld] = useState("");
  const [pw1, setPw1] = useState("");
  const [pw2, setPw2] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const reset = () => {
    setForm("");
    setOld("");
    setPw1("");
    setPw2("");
    setError(null);
  };
  async function backup() {
    const target = await saveDialog({ defaultPath: "Signatures-backup.vault", filters: [{ name: tr("Signature vault"), extensions: ["vault"] }] });
    if (typeof target !== "string") return;
    try {
      await cmdVaultBackup(target);
      store.notify(tr("Backup of the vault saved. It opens with the same password."));
    } catch (e) {
      setError(errText(e));
    }
  }
  async function chooseBackup() {
    const p = await openDialog({ multiple: false, filters: [{ name: tr("Signature vault"), extensions: ["vault"] }] });
    if (typeof p !== "string") return;
    reset();
    setSource(p);
    setForm("restore");
  }
  async function go() {
    setBusy(true);
    try {
      if (form === "password") {
        await cmdVaultChangePassword(old, pw1);
        store.notify(tr("The vault has a new password. Backups made earlier keep the old one."));
      } else {
        const n = await cmdVaultRestore(source, old);
        store.notify(tr("Signatures added from the backup: {0}", n));
      }
      reset();
      await store.loadVault();
    } catch (e) {
      setError(vaultError(e));
    } finally {
      setBusy(false);
    }
  }
  const problem = form === "password" ? vaultPwProblem(pw1, pw2) : null;
  return (
    <div className="vault-box">
      {vault.signatures.length ? (
        <ul className="qs-list">
          {vault.signatures.map((s) => (
            <VaultRow key={s.id} s={s} />
          ))}
        </ul>
      ) : (
        <p className="muted">{tr("The vault is empty.")}</p>
      )}
      {form && (
        <div className="vault-form">
          <input type="password" aria-label={form === "password" ? "Current password" : "Backup password"} placeholder={form === "password" ? tr("Current password") : tr("Password of the backup")} value={old} autoFocus autoComplete="off" onChange={(e) => setOld(e.target.value)} />
          {form === "password" && (
            <>
              <input type="password" aria-label="New password" placeholder={tr("New password")} value={pw1} autoComplete="new-password" onChange={(e) => setPw1(e.target.value)} />
              <input type="password" aria-label="Repeat new password" placeholder={tr("Repeat password")} value={pw2} autoComplete="new-password" onChange={(e) => setPw2(e.target.value)} />
            </>
          )}
        </div>
      )}
      {(error || (pw1 && problem)) && <p className="qs-error" role="alert">{error ?? problem}</p>}
      <div className="vault-tools">
        {form ? (
          <>
            <button className="primary" onClick={() => void go()} disabled={!old || !!problem || busy}>
              {busy ? tr("One moment…") : form === "password" ? tr("Change Password") : tr("Add from Backup")}
            </button>
            <button onClick={reset}>{tr("Cancel")}</button>
          </>
        ) : (
          <>
            <button onClick={() => void store.lockVault()}>{tr("Lock Now")}</button>
            <button onClick={() => { reset(); setForm("password"); }}>{tr("Change Password…")}</button>
            <button onClick={() => void backup()}>{tr("Back Up…")}</button>
            <button onClick={() => void chooseBackup()}>{tr("Restore a Backup…")}</button>
          </>
        )}
      </div>
      <p className="muted">{tr("The vault locks itself after 5 minutes without use and when Stitchup closes.")}</p>
    </div>
  );
}

function SavedRow({ s }: { s: SavedSignature }) {
  const vaultOpen = useAppState().vault.unlocked;
  const [moving, setMoving] = useState(false);
  async function moveIn() {
    if (s.protected && !moving) {
      setMoving(true);
      setAsking(false);
      return;
    }
    try {
      await cmdVaultMoveIn(s.id, s.protected ? pw : undefined);
      store.notify(tr("Signature “{0}” moved into the vault", s.name));
    } catch (e) {
      setError(errText(e) === "wrong password" ? tr("Wrong password") : errText(e));
    }
    await store.loadVault();
    await store.loadSignatures();
  }
  const [asking, setAsking] = useState(false);
  const [pw, setPw] = useState("");
  const [error, setError] = useState<string | null>(null);
  async function remove() {
    try {
      await cmdQuickSignDelete(s.id, s.protected ? pw : undefined);
      await store.loadSignatures();
      store.notify(tr("Signature “{0}” deleted", s.name));
    } catch (e) {
      setError(errText(e) === "wrong password" ? tr("Wrong password") : errText(e));
    }
  }
  return (
    <li className="qs-row">
      <span className="qs-thumb">{s.preview ? <img src={`data:image/png;base64,${s.preview}`} alt="" /> : <span title={tr("Protected by a password")}>🔒</span>}</span>
      <span className="qs-name">
        <b>{s.name}</b>
        <span className="muted"> — {s.protected ? tr("password protected") : tr("no password")}, {new Date(s.created * 1000).toLocaleDateString()}</span>
      </span>
      {moving ? (
        <span className="qs-confirm">
          <input type="password" aria-label={`Password for ${s.name}`} placeholder={tr("Password")} value={pw} autoFocus onChange={(e) => setPw(e.target.value)} />
          <button onClick={() => void moveIn()} disabled={!pw}>
            {tr("Move")}
          </button>
          <button onClick={() => { setMoving(false); setPw(""); setError(null); }}>{tr("Cancel")}</button>
        </span>
      ) : asking ? (
        <span className="qs-confirm">
          {s.protected && <input type="password" aria-label={`Password for ${s.name}`} placeholder={tr("Password")} value={pw} onChange={(e) => setPw(e.target.value)} />}
          <button onClick={() => void remove()} disabled={s.protected && !pw}>
            {tr("Delete")}
          </button>
          <button onClick={() => setAsking(false)}>{tr("Keep")}</button>
        </span>
      ) : (
        <span className="qs-actions">
          <button
            onClick={() => {
              close();
              void store.useSignature(s);
            }}>
            {tr("Place")}
          </button>
          {vaultOpen && <button onClick={() => void moveIn()}>{tr("Move to Vault")}</button>}
          <button onClick={() => setAsking(true)}>{tr("Delete…")}</button>
        </span>
      )}
      {error && <span className="qs-error">{error}</span>}
    </li>
  );
}

/** QuickSign ▸ Manage Signatures. */
export function QuickSignManageDialog() {
  const app = useAppState();
  const [dir, setDir] = useState("");
  useEffect(() => {
    void store.loadSignatures();
    void store.loadVault();
    cmdQuickSignDir().then(setDir, () => {});
  }, []);
  return (
    <Modal title={tr("Saved Signatures")} onClose={close}>
      <p className="muted">{tr("Saved signatures appear in Security ▸ QuickSign: choose one there (or press Place here) and click on the page.")}</p>
      <h3 className="vault-title">
        {app.vault.unlocked ? "🔓" : "🔒"} {tr("Signature vault")}
      </h3>
      {app.vault.unlocked ? <VaultOpen /> : <VaultLocked key={String(app.vault.exists)} />}
      {app.vault.exists && (
        <p className="muted qs-dir">
          {tr("Vault file:")} <code>{app.vault.path}</code>
        </p>
      )}
      {app.signatures.length > 0 && <h3 className="vault-title">{tr("Outside the vault")}</h3>}
      {app.signatures.length ? (
        <ul className="qs-list">
          {app.signatures.map((s) => (
            <SavedRow key={s.id} s={s} />
          ))}
        </ul>
      ) : (
        !app.vault.exists && <p className="muted">{tr("No saved signatures yet.")}</p>
      )}
      {dir && app.signatures.length > 0 && (
        <p className="muted qs-dir">
          {tr("Stored on this computer in:")} <code>{dir}</code>
        </p>
      )}
      <p className="muted">{tr("A signature placed on a page can be copied by anyone who gets that PDF. The vault protects the ones kept here.")}</p>
      <div className="modal-actions">
        <button onClick={() => store.setDialog("quickSignNew")}>{tr("Create New Signature…")}</button>
        <button onClick={close}>{tr("Close")}</button>
      </div>
    </Modal>
  );
}
