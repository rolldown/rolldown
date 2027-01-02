await new Promise((resolve) => setTimeout(resolve, 100));
(globalThis.log ??= []).push('slow');
