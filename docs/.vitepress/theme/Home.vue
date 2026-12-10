<script setup>
import Hero from './Hero.vue';
// import TrustedBy from '@components/oss/TrustedBy.vue'
import HeadingSection from '@voidzero-dev/vitepress-theme/src/components/oss/HeadingSection.vue';
import RolldownFeatureGrid from './FeatureGrid.vue';
import Sponsors from '@voidzero-dev/vitepress-theme/src/components/oss/Sponsors.vue';
import Spacer from '@voidzero-dev/vitepress-theme/src/components/shared/Spacer.vue';
import Footer from '@voidzero-dev/vitepress-theme/src/components/oss/Footer.vue';
</script>

<template>
  <Hero />
  <!-- 'framer' requires public/trusted-by/framer.svg -->
  <!-- <TrustedBy :logos="['framer', 'angular']" /> -->
  <HeadingSection heading="Bundling with Rolldown" />
  <RolldownFeatureGrid />
  <Sponsors
    description="Rolldown is free and open source, made possible by a full-time team and passionate open-source contributors."
    sponsorLinkText="Contribute"
    sponsorLink="/contribution-guide"
  />
  <Spacer />
  <Footer
    heading="Build your first bundle"
    subheading="Write a TypeScript entry and run the generated JavaScript."
    button-text="Get started"
    button-link="/guide/getting-started"
  />
</template>
