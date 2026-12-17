import { useMutation } from "@tanstack/react-query";
import { useEffect, useState } from "react";
import type { FleetBrokerSetting } from "../bindings/FleetBrokerSetting";
import type { FleetBrokerTestSummary } from "../bindings/FleetBrokerTestSummary";
import type { FleetView } from "../bindings/FleetView";
import { FixWithAgent } from "../components/details/SendToT3";
import { Icon } from "../components/icons";
import { Button, Card, ErrorText } from "../components/ui";
import { LB_TEXT } from "../lib/loadBalancingText";
import { brokerSetupBrief } from "../lib/t3";
import { commands, errorText, isTauri } from "../lib/tauri";

const T = LB_TEXT.settings;

/**
 * Guided Fleet service connection form shared by the Load balancing screen and Settings.
 * Tests the live connection before saving, keeps the draft on any failure, and offers a
 * "Save anyway" fallback plus a "Fix with agent" handoff.
 */
export function BrokerSetting({
  saved,
  view,
  embedded = false,
  onConnected,
}: {
  saved: FleetBrokerSetting | null;
  view?: FleetView;
  embedded?: boolean;
  onConnected?: () => void;
}) {
  const [confirmed, setConfirmed] = useState(saved);
  const [address, setAddress] = useState(saved?.address ?? "");
  const [tokenFile, setTokenFile] = useState(saved?.tokenFile ?? "");
  const [verified, setVerified] = useState<FleetBrokerTestSummary | null>(null);
  const [testError, setTestError] = useState<string | null>(null);

  useEffect(() => {
    setConfirmed((prev) => {
      if (prev?.address === saved?.address && prev?.tokenFile === saved?.tokenFile) return prev;
      setAddress(saved?.address ?? "");
      setTokenFile(saved?.tokenFile ?? "");
      return saved;
    });
  }, [saved]);

  const saveDirect = useMutation({
    mutationFn: async (s: FleetBrokerSetting) => {
      await commands.setBrokerSetting(s.address, s.tokenFile);
      return (await commands.getConfig()).broker;
    },
    onSuccess: (stored) => {
      setConfirmed(stored);
      setAddress(stored?.address ?? "");
      setTokenFile(stored?.tokenFile ?? "");
      setTestError(null);
      if (stored) onConnected?.();
      else setVerified(null);
    },
  });

  const testAndSave = useMutation({
    mutationFn: async (s: FleetBrokerSetting) => {
      setTestError(null);
      setVerified(null);
      const summary = await commands.testBrokerSetting(s.address, s.tokenFile);
      await commands.setBrokerSetting(s.address, s.tokenFile);
      const stored = (await commands.getConfig()).broker;
      return { summary, stored };
    },
    onSuccess: ({ summary, stored }) => {
      setVerified(summary);
      setConfirmed(stored);
      setAddress(stored?.address ?? "");
      setTokenFile(stored?.tokenFile ?? "");
      onConnected?.();
    },
    onError: (err) => {
      setTestError(errorText(err));
    },
  });

  const browse = useMutation({
    mutationFn: commands.pickTokenFile,
    onSuccess: (picked) => {
      if (picked) {
        setTokenFile(picked);
        setTestError(null);
      }
    },
  });

  const busy = saveDirect.isPending || testAndSave.isPending;
  const changed = address.trim() !== (confirmed?.address ?? "") || tokenFile.trim() !== (confirmed?.tokenFile ?? "");
  const hasBoth = address.trim().length > 0 && tokenFile.trim().length > 0;
  const canSubmit = isTauri && !busy && (changed || (hasBoth && testError !== null));

  const body = (
    <Card className={`${embedded ? "" : "mt-2"} px-4 py-3.5 text-[12.5px]`}>
      {!embedded && <p className="mb-3 text-ink-2">{T.intro}</p>}
      <form
        className="space-y-3"
        onSubmit={(e) => {
          e.preventDefault();
          if (!address.trim() && !tokenFile.trim()) {
            saveDirect.mutate({ address: "", tokenFile: "" });
            return;
          }
          testAndSave.mutate({ address, tokenFile });
        }}
      >
        <div>
          <label className="mb-1 block text-[12px] font-medium" htmlFor="broker-address">
            {T.addressLabel}
          </label>
          <input
            id="broker-address"
            type="text"
            value={address}
            onChange={(e) => {
              setAddress(e.currentTarget.value);
              setTestError(null);
              setVerified(null);
            }}
            placeholder={T.addressPlaceholder}
            aria-label={T.addressLabel}
            disabled={!isTauri || busy}
            className="input mono min-w-0 text-[12px] disabled:opacity-50"
          />
          <p className="mt-1 text-[11.5px] text-ink-2">{T.addressHint}</p>
        </div>

        <div>
          <label className="mb-1 block text-[12px] font-medium" htmlFor="broker-token-file">
            {T.tokenLabel}
          </label>
          <div className="flex items-center gap-2">
            <input
              id="broker-token-file"
              type="text"
              value={tokenFile}
              onChange={(e) => {
                setTokenFile(e.currentTarget.value);
                setTestError(null);
                setVerified(null);
              }}
              placeholder={T.tokenPlaceholder}
              aria-label={T.tokenLabel}
              disabled={!isTauri || busy}
              className="input mono min-w-0 flex-1 text-[12px] disabled:opacity-50"
            />
            <Button small disabled={!isTauri || busy || browse.isPending} onClick={() => browse.mutate()}>
              <Icon name="folder" size={13} />
              {T.browse}
            </Button>
          </div>
          <p className="mt-1 text-[11.5px] text-ink-2">{T.tokenHint}</p>
        </div>

        <div className="flex flex-wrap items-center justify-between gap-2 pt-1">
          <div className="flex flex-wrap items-center gap-2">
            <Button small variant="primary" type="submit" disabled={!canSubmit}>
              {testAndSave.isPending ? T.testing : T.save}
            </Button>
            {testError && hasBoth && (
              <Button small disabled={!isTauri || busy} onClick={() => saveDirect.mutate({ address, tokenFile })}>
                {T.saveAnyway}
              </Button>
            )}
            {confirmed && (
              <Button small variant="ghost" disabled={!isTauri || busy} onClick={() => saveDirect.mutate({ address: "", tokenFile: "" })}>
                {T.remove}
              </Button>
            )}
          </div>
          {view && (
            <FixWithAgent
              view={view}
              sendKey="broker-setup"
              title={T.fixTitle}
              label={T.fixWithAgent}
              tooltip={T.fixTooltip}
              buildBrief={() => brokerSetupBrief(view, address, tokenFile, testError, Date.now())}
            />
          )}
        </div>
      </form>

      {verified && (
        <p role="status" className="mt-2.5 text-[12px] text-[var(--ok-ink)]">
          {T.testOk(verified.environments, verified.held)}
        </p>
      )}
      {testError && <ErrorText error={testError} className="mt-2.5" />}
      {saveDirect.isError && <ErrorText error={saveDirect.error} className="mt-2.5" />}
      {browse.isError && <ErrorText error={browse.error} className="mt-2.5" />}
    </Card>
  );

  if (embedded) return body;
  return (
    <>
      <h2 className="mt-5 text-[13px] font-semibold">{T.heading}</h2>
      {body}
    </>
  );
}
