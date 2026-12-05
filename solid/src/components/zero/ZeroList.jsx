import { For, Show } from 'solid-js';
import { inventoryListingHref } from '@market/inventory-listings.js';
import { lineKeyOf, lineLocation, lineQuantity, pickChoices } from '@market/zero-pick.js';
import { FacetBadges, IssueBadge, linePrice, LocationText, lineWhere, PtPlace, TakeBits } from './zero-bits.jsx';

/**
 * Compact picking table: every line in order under its game header.
 * Also the print layout (forced by @media print even in the image views).
 * `readOnly` drops the actions (the "waiting for the next merge" list).
 */
export default function ZeroList(props) {
  return (
    <div class={['zero-list', { 'is-print-only': props.printOnly }]} aria-hidden={props.printOnly ? 'true' : undefined}>
      <div class="zero-list-head" aria-hidden="true">
        <span class="zero-print-box-col" />
        <span>Location</span>
        <span>Card</span>
        <span>Set</span>
        <span>Rarity</span>
        <span>Details</span>
        <span>Price</span>
        <span>Picked</span>
        <span class="zero-list-actions-col" />
      </div>
      <For each={props.groups}>
        {(group) => (
          <section class="zero-list-group">
            <h3 class="zero-game-head">
              {group.label}
              <span>{group.cards} card{group.cards === 1 ? '' : 's'}</span>
            </h3>
            <ol class="zero-list-rows">
              <For each={group.lines}>
                {(entry) => {
                  const line = () => entry.line;
                  const key = () => lineKeyOf(line());
                  const pick = () => props.pickOf(line());
                  const quantity = () => lineQuantity(line());
                  const busy = () => Boolean(props.isBusy?.(line()));
                  const done = () => props.isDone(line());
                  const chooser = () => pickChoices(line(), { enabled: true });
                  const pickTitle = () => {
                    if (done() || !line().ownTaken) return chooser().ownBox.label || 'the box this line names';
                    return chooser().notice || "That box's copy was already picked for another line; choose another box";
                  };
                  return (
                    <li
                      class={['zero-row', {
                        'is-picked': props.isDone(line()),
                        'has-issue': Boolean(pick().issue),
                        'is-match': props.matches?.has(key()),
                        'is-current': props.current === key(),
                        'is-blocked': !done() && chooser().blocked,
                      }]}
                      data-zero-line={props.printOnly ? undefined : key()}
                    >
                      <span class="zero-print-box" aria-hidden="true" />
                      <span class="zero-row-loc">
                        <span class="zero-row-place">{props.places.get(key())}</span>
                        <strong class={{ 'is-empty': !lineLocation(line()) }}><LocationText item={line()} /></strong>
                        <TakeBits item={line()} />
                        <Show when={!props.printOnly && !props.readOnly && !done() && chooser().choices.length}>
                          <span class="zero-box-choice" role="group" aria-label="Pick from another box">
                            <For each={chooser().choices}>
                              {(copy) => (
                                <Show
                                  when={copy.eligible}
                                  fallback={(
                                    <span
                                      class="zero-box-off is-out"
                                      title={copy.taken ? 'Already picked for another line' : 'This box holds fewer copies than this line'}
                                    >
                                      from {copy.label}
                                      <Show when={copy.quantityAvailable != null}> ({copy.quantityAvailable} available)</Show>
                                      <Show when={copy.taken}> · taken</Show>
                                      <Show when={!copy.taken && copy.short}> · too few</Show>
                                    </span>
                                  )}
                                >
                                  <button class="btn ghost" type="button" disabled={busy()} onClick={() => props.onPick(line(), copy.listingId)}>
                                    Pick from {copy.label}
                                    <Show when={copy.quantityAvailable != null}> ({copy.quantityAvailable} available)</Show>
                                  </button>
                                </Show>
                              )}
                            </For>
                          </span>
                        </Show>
                        <Show when={!props.printOnly && !props.readOnly && !done() && chooser().notice}>
                          <span class="zero-no-other" role="status">{chooser().notice}</span>
                        </Show>
                      </span>
                      <span class="zero-row-name">
                        <Show when={line().cardId} fallback={<strong>{line().name}</strong>}>
                          <a href={inventoryListingHref(line())}><strong>{line().name}</strong></a>
                        </Show>
                        <Show when={line().nameEn}><small>{line().nameEn}</small></Show>
                        <Show when={props.pickedFromOf?.(line())}><span class="zero-picked-from">{props.pickedFromOf(line())}</span></Show>
                        <Show when={!props.printOnly && props.notes?.[key()]}>
                          <span class="zero-inventory-note" role="status">{props.notes[key()]}</span>
                        </Show>
                        <Show when={!props.printOnly && props.errors?.[key()]}>
                          <span class="zero-save-error" role="alert">{props.errors[key()]}</span>
                        </Show>
                      </span>
                      <span class="zero-row-set thread-meta">{lineWhere(line())}</span>
                      <span class="zero-row-rarity thread-meta">{line().rarity || ''}</span>
                      <span class="zero-row-facets">
                        <FacetBadges item={line()} />
                        <PtPlace item={line()} />
                        <IssueBadge issue={pick().issue} />
                      </span>
                      <span class="zero-row-price">{linePrice(line())}</span>
                      <span class="zero-row-picked">{pick().picked}/{quantity()}</span>
                      <Show when={!props.printOnly && !props.readOnly}>
                        <span class="zero-row-actions">
                          <button
                            class={['btn', 'zero-pick-btn', { ghost: done(), on: done() }]}
                            type="button"
                            disabled={busy() || (Boolean(line().ownTaken) && !done())}
                            title={pickTitle()}
                            aria-pressed={done() ? 'true' : 'false'}
                            onClick={() => (done() ? props.onUndo(line()) : props.onPick(line()))}
                          >
                            {busy() ? 'Saving…' : done() ? 'Undo' : 'Pick'}
                          </button>
                          <Show when={!done() && chooser().offers.length}>
                            <button class="btn ghost" type="button" disabled={busy()} onClick={() => props.onSwap(line())}>Other box…</button>
                          </Show>
                          <Show when={!done() && chooser().blocked && props.onUnavailable}>
                            <button class="btn zero-unavailable" type="button" disabled={busy()} onClick={() => props.onUnavailable(line())}>
                              Mark unavailable
                            </button>
                          </Show>
                          <Show
                            when={pick().issue}
                            fallback={<button class="btn ghost" type="button" onClick={() => props.onIssue(line())}>Report issue</button>}
                          >
                            <button class="btn ghost" type="button" onClick={() => props.onIssue(line())}>Edit issue</button>
                            <button class="btn ghost" type="button" onClick={() => props.onClearIssue(line())}>Clear issue</button>
                          </Show>
                        </span>
                      </Show>
                    </li>
                  );
                }}
              </For>
            </ol>
          </section>
        )}
      </For>
    </div>
  );
}
