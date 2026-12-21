// SPDX-License-Identifier: AGPL-3.0-or-later
import type { CDPSession, ElementHandle, Page } from 'playwright';

export class TargetChanged extends Error {}
export function validAccessibility(options: unknown): boolean;
export function validTarget(target: unknown): boolean;
export function sessionHTML(page: Page): Promise<{ html: string; title: string }>;
export function accessPrompt(): number;
export class AccessibleControls {
  constructor(page: Page, cdp: CDPSession);
  clear(): void;
  take(options: unknown): Promise<unknown>;
  target(target: unknown): Promise<ElementHandle<Element>>;
}
